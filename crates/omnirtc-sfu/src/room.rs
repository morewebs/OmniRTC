//! One room: moves every published packet to the peers that should get it. No sockets; time
//! and datagrams come in, datagrams and events go out.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use omnirtc_core::allocator::{Layer, Priority, Source};
use omnirtc_core::opus;
use omnirtc_core::path::{KEEPALIVE, is_binding_success, parse_binding_request};
use omnirtc_core::ration::Plan;
use omnirtc_core::red::{self, Frame};
use omnirtc_core::video::{VideoInfo, parse_h264, parse_vp8, rewrite_vp8};
use str0m::format::{Codec, PayloadParams};
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::rtcp::Rtcp;
use str0m::rtp::{ExtensionValues, RawPacket, RtpPacket};
use str0m::{Event as RtcEvent, IceConnectionState, Input, Output};

use crate::forward::Incoming;
use crate::meter::{LayerMeter, Speakers};
use crate::peer::{
    Path, Peer, PeerMetrics, Publication, Queued, RECENT, RED_PT, Recent, protocol_code,
};
use crate::voices::Packed;
use crate::{Error, Event, Permissions, Result, TrackKind};

/// A datagram to put on the network.
#[derive(Debug, Clone)]
pub struct Datagram {
    pub protocol: Protocol,
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub payload: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Out {
    pub datagrams: Vec<Datagram>,
    pub events: Vec<Event>,
}

/// Silence after which a connected peer gets a keepalive, so it can tell a quiet room from a
/// dead path.
const KEEPALIVE_AFTER: Duration = Duration::from_millis(100);
/// Every attempt made during an outage leaves pairs that keep checking for a long time after, so
/// all of them have to be remembered: a forgotten one would look like a new start.
const SEEN_UFRAGS: usize = 128;
const ALLOCATE_EVERY: Duration = Duration::from_millis(200);
const SPEAKERS_EVERY: Duration = Duration::from_millis(300);
/// The speaker stays favoured this long after falling silent.
const SPEAKER_STICKS: Duration = Duration::from_secs(3);
/// Video that waited this long for its turn is stale: drop it and start from a new keyframe.
const PATIENCE: [Duration; 2] = [Duration::from_millis(1_500), Duration::from_millis(600)];

/// How long nothing at all must have been sent before a paused picture is sent unaffordably. Talk
/// stops for a few seconds all the time, and the picture would be in the way when it resumes.
const TRIAL_AFTER: Duration = Duration::from_secs(10);

fn rank(rid: Option<&str>) -> u8 {
    match rid {
        Some("h" | "f" | "high" | "full") => 2,
        Some("m" | "mid" | "medium") => 1,
        _ => 0,
    }
}

/// A path heard from this recently still works, whatever the peer is checking besides it.
const PATH_ALIVE: Duration = Duration::from_millis(200);

pub struct Room {
    peers: HashMap<String, Peer>,
    permissions: HashMap<String, Permissions>,
    speakers: Speakers,
    local_udp: SocketAddr,
    local_tcp: Option<SocketAddr>,
    /// Whether cameras may be paused to protect voice and screen share on a weak link.
    pause_cameras: bool,
    generation: u64,
    changed: bool,
    last_allocation: Option<Instant>,
    last_speakers: Option<(Instant, Vec<String>)>,
    speaker: Option<(String, Instant)>,
}

impl Room {
    pub fn new(local_udp: SocketAddr, local_tcp: Option<SocketAddr>, pause_cameras: bool) -> Self {
        Room {
            peers: HashMap::new(),
            permissions: HashMap::new(),
            speakers: Speakers::default(),
            local_udp,
            local_tcp,
            pause_cameras,
            generation: 0,
            changed: false,
            last_allocation: None,
            last_speakers: None,
            speaker: None,
        }
    }

    /// Returns the username fragment that routes this peer's first packets.
    pub fn add_peer(
        &mut self,
        id: &str,
        permissions: Permissions,
        spotlight: bool,
        now: Instant,
    ) -> Result<String> {
        self.permissions.insert(id.to_string(), permissions);
        self.generation += 1;
        let mut peer = Peer::new(
            self.generation,
            spotlight,
            self.local_udp,
            self.local_tcp,
            now,
        )?;
        let ufrag = peer.local_ufrag();
        self.peers.insert(id.to_string(), peer);
        self.changed = true;
        Ok(ufrag)
    }

    pub fn remove_peer(&mut self, id: &str) {
        self.changed |= self.peers.remove(id).is_some();
        self.permissions.remove(id);
        self.speakers.remove(id);
    }

    pub fn has_peer(&self, id: &str) -> bool {
        self.peers.contains_key(id)
    }

    pub fn metrics(&self, id: &str) -> Option<PeerMetrics> {
        self.peers.get(id).map(|peer| peer.metrics.clone())
    }

    pub fn all_metrics(&self) -> impl Iterator<Item = (&String, PeerMetrics)> {
        self.peers
            .iter()
            .map(|(id, peer)| (id, peer.metrics.clone()))
    }

    pub fn set_permissions(&mut self, id: &str, permissions: Permissions) {
        self.permissions.insert(id.to_string(), permissions);
    }

    /// A spotlighted peer's camera is kept and improved first.
    pub fn set_spotlight(&mut self, id: &str, spotlight: bool) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.spotlight = spotlight;
        }
    }

    /// What the peer's connection has sent and received since the last call.
    #[cfg(test)]
    pub(crate) fn tap(&mut self, id: &str) -> Vec<crate::proving::Tapped> {
        self.peers
            .get_mut(id)
            .map(|peer| std::mem::take(&mut peer.tap))
            .unwrap_or_default()
    }

    /// What the peer's downlink is believed to carry right now.
    #[cfg(test)]
    pub(crate) fn estimate(&self, id: &str) -> u64 {
        self.peers.get(id).map_or(0, |peer| peer.bwe.estimate_bps())
    }

    fn peer(&mut self, id: &str) -> Result<&mut Peer> {
        self.peers
            .get_mut(id)
            .ok_or_else(|| Error::NotFound(format!("media peer {id} not found")))
    }

    pub fn accept_offer(&mut self, id: &str, sdp: &str) -> Result<String> {
        self.peer(id)?.accept_offer(sdp)
    }

    /// The peer is ready to be offered what others publish.
    pub fn subscribe(&mut self, id: &str) -> Result<()> {
        let peer = self.peer(id)?;
        if !peer.offer_accepted {
            return Err(Error::Media(
                "negotiate the initial media connection first".into(),
            ));
        }
        peer.ready = true;
        self.changed = true;
        Ok(())
    }

    pub fn accept_answer(&mut self, id: &str, sdp: &str, now: Instant) -> Result<()> {
        let added = self.peer(id)?.accept_answer(sdp)?;
        self.changed = true;
        for (publisher, generation, mid) in added {
            if let Some(publisher) = self
                .peers
                .get_mut(&publisher)
                .filter(|p| p.generation == generation)
            {
                publisher.request_keyframe(mid, 0, now);
            }
        }
        Ok(())
    }

    /// The signalling connection to this peer was replaced while its media kept running:
    /// repeat whatever it may have missed. `None` if there is no usable peer to keep, or if it
    /// belongs to another connection (`ufrag`) of the same participant, such as a second device.
    pub fn resume(&mut self, id: &str, ufrag: &str) -> Option<Option<Event>> {
        let peer = self
            .peers
            .get_mut(id)
            .filter(|peer| peer.offer_accepted && peer.first_ufrag.as_deref() == Some(ufrag))?;
        Some(peer.resend_offer(id, None))
    }

    pub fn add_ice_candidate(&mut self, id: &str, candidate: &str) -> Result<()> {
        self.peer(id)?.add_remote_candidate(candidate)
    }

    pub fn mark_screen_share_mid(&mut self, id: &str, mid: &str) {
        if let Some(peer) = self.peers.get_mut(id) {
            self.changed |= peer.mark_screen(mid);
        }
    }

    /// Feed one datagram from `id`. Returns whether it was a connectivity check that verified,
    /// which makes its source address this peer's.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn receive(
        &mut self,
        id: &str,
        protocol: Protocol,
        source: SocketAddr,
        destination: SocketAddr,
        payload: &[u8],
        now: Instant,
        out: &mut Out,
    ) -> Result<bool> {
        let Some(peer) = self.peers.get_mut(id).filter(|peer| peer.offer_accepted) else {
            return Ok(false);
        };
        if peer.path.current() == Some((protocol_code(protocol), source)) {
            peer.path_heard = now;
        }
        // A check under a new username fragment is the peer on a new network.
        let check = parse_binding_request(payload);
        let replaced = check
            .as_ref()
            .filter(|check| {
                peer.remote_ufrag()
                    .is_some_and(|known| known != check.remote_ufrag)
            })
            .and_then(|check| peer.set_remote_ufrag(check.remote_ufrag));
        let receive = Receive::new(protocol, source, destination, payload)
            .map_err(|e| Error::Media(format!("invalid packet: {e}")))?;
        let input = Input::Receive(now, receive);
        // Only checks are put to str0m. Other packets are here because their address passed one;
        // str0m would refuse those from any pair but the one it happened to nominate first.
        if check.is_some() && !peer.rtc.accepts(&input) {
            if let Some(old) = replaced {
                peer.set_remote_ufrag(&old);
            }
            return Ok(false);
        }
        peer.rtc
            .handle_input(input)
            .map_err(|e| Error::Media(format!("str0m input failed: {e}")))?;
        let first = out.datagrams.len();
        self.drive(vec![id.to_string()], now, out);
        let Some(check) = check else { return Ok(false) };
        let verified = out.datagrams[first..]
            .iter()
            .any(|d| d.destination == source && is_binding_success(&d.payload));
        if let Some(peer) = self.peers.get_mut(id) {
            if verified {
                // Checks of the generation before keep coming after a restart; only a
                // fragment never seen means the client started over.
                if !peer.ufrags.iter().any(|seen| seen == check.remote_ufrag) {
                    // Not over TCP: it delivers, late, the checks of every attempt made while
                    // the network was gone.
                    if !peer.ufrags.is_empty() && protocol == Protocol::Udp {
                        peer.path.restarted();
                    }
                    peer.ufrags.push_back(check.remote_ufrag.to_string());
                    if peer.ufrags.len() > SEEN_UFRAGS {
                        peer.ufrags.pop_front();
                    }
                }
                let before = peer.path.current();
                let alive = now.saturating_duration_since(peer.path_heard) < PATH_ALIVE;
                let checked = (protocol_code(protocol), source);
                // What an earlier attempt still sends says nothing about where the peer is now.
                let newest = peer
                    .ufrags
                    .back()
                    .is_some_and(|last| last == check.remote_ufrag);
                if newest || check.use_candidate {
                    peer.path.verified(checked, check.use_candidate, alive);
                }
                if peer.path.current() != before {
                    peer.path_heard = now;
                    if before.is_some() {
                        peer.bwe.path_changed();
                    }
                }
            } else if let Some(old) = replaced {
                peer.set_remote_ufrag(&old);
            }
        }
        Ok(verified)
    }

    /// Advance time: timers, paced packets, layer allocation, new offers.
    pub(crate) fn tick(&mut self, now: Instant, out: &mut Out) {
        if self
            .last_allocation
            .is_none_or(|at| now.duration_since(at) >= ALLOCATE_EVERY)
        {
            self.last_allocation = Some(now);
            self.allocate(now);
        }
        self.report_speakers(now, out);
        let mut due = Vec::new();
        for (id, peer) in &mut self.peers {
            if !peer.offer_accepted {
                continue;
            }
            if let Some(offer) = peer.resend_offer(id, Some(now)) {
                out.events.push(offer);
            }
            let flushed = flush_voices(peer, now);
            if flushed || !peer.pacer.is_empty() || now >= peer.next_timeout {
                due.push(id.clone());
            }
            if peer.connected
                && now.saturating_duration_since(peer.last_sent) >= KEEPALIVE_AFTER
                && let Some((code, addr)) = peer.path.current()
            {
                peer.last_sent = now;
                out.datagrams.push(Datagram {
                    protocol: if code == 0 {
                        Protocol::Udp
                    } else {
                        Protocol::Tcp
                    },
                    source: self.local_udp,
                    destination: addr,
                    payload: KEEPALIVE.to_vec(),
                });
            }
        }
        self.drive(due, now, out);
    }

    /// Run the named peers, and everyone their packets reach, until nothing more comes out.
    pub(crate) fn drive(&mut self, mut ids: Vec<String>, now: Instant, out: &mut Out) {
        while let Some(id) = ids.pop() {
            let mut arrived = Vec::new();
            self.pace(&id, now);
            self.poll(&id, now, out, &mut arrived);
            let mut touched = HashSet::new();
            for (mid, packet) in arrived {
                self.route(&id, mid, packet, now, out, &mut touched);
            }
            for other in touched {
                if !ids.contains(&other) {
                    ids.push(other);
                }
            }
        }
        if std::mem::take(&mut self.changed) {
            self.offer_changes(now, out);
        }
    }

    fn offer_changes(&mut self, now: Instant, out: &mut Out) {
        let publications: HashMap<Publication, TrackKind> = self
            .peers
            .iter()
            .flat_map(|(id, peer)| {
                peer.inbound
                    .iter()
                    .filter(|&(mid, &kind)| {
                        kind != TrackKind::Screen || peer.screens_live.contains(mid)
                    })
                    .map(move |(&mid, &kind)| ((id.clone(), peer.generation, mid), kind))
            })
            .collect();
        for (id, peer) in &mut self.peers {
            if let Some(offer) = peer.offer(id, &publications, now) {
                out.events.push(offer);
                peer.next_timeout = now;
            }
        }
    }

    /// Release queued video at the rate this subscriber's link carries.
    fn pace(&mut self, id: &str, now: Instant) {
        let Some(peer) = self.peers.get_mut(id) else {
            return;
        };
        if peer.pacer.is_empty() {
            return;
        }
        let mut stale = Vec::new();
        for (class, patience) in PATIENCE.iter().enumerate() {
            if peer.pacer.waiting(class, now) > *patience {
                stale.extend(peer.pacer.clear(class).into_iter().map(|p| p.source));
            }
        }
        for source in stale.drain(..).collect::<HashSet<_>>() {
            if let Some(subscription) = peer.subscriptions.get_mut(&source) {
                subscription.forward.interrupt();
            }
        }
        let rate = (peer.bwe.estimate_bps() * 5 / 4).max(300_000);
        let ready = peer.pacer.drain(rate, now);
        for packet in ready {
            peer.traffic.bytes[3] += packet.payload.len() as u64;
            peer.write(packet, true);
        }
    }

    fn poll(&mut self, id: &str, now: Instant, out: &mut Out, arrived: &mut Vec<(Mid, RtpPacket)>) {
        // str0m settles the DTLS role while accepting the first offer.
        let Some(peer) = self.peers.get_mut(id).filter(|peer| peer.offer_accepted) else {
            return;
        };
        if let Err(error) = peer.rtc.handle_input(Input::Timeout(now)) {
            tracing::debug!(%error, "str0m timeout input failed");
            return;
        }
        let mut keyframes = Vec::new();
        loop {
            match peer.rtc.poll_output() {
                Ok(Output::Timeout(at)) => {
                    peer.next_timeout = at;
                    break;
                }
                Ok(Output::Transmit(t)) => {
                    let payload = t.contents.to_vec();
                    let path = peer.path.current().map(|(code, addr)| Path {
                        protocol: if code == 0 {
                            Protocol::Udp
                        } else {
                            Protocol::Tcp
                        },
                        addr,
                    });
                    // Answers to checks go where the check came from; everything else goes to
                    // the path the peer last chose.
                    let stun = payload.first().is_some_and(|byte| *byte < 4);
                    let (protocol, destination) = match path {
                        Some(path) if !stun => (path.protocol, path.addr),
                        _ => (t.proto, t.destination),
                    };
                    peer.last_sent = now;
                    out.datagrams.push(Datagram {
                        protocol,
                        source: t.source,
                        destination,
                        payload,
                    });
                }
                Ok(Output::Event(event)) => match event {
                    RtcEvent::IceConnectionStateChange(state) => {
                        peer.connected = matches!(
                            state,
                            IceConnectionState::Connected | IceConnectionState::Completed
                        );
                        peer.metrics.ice_state = match state {
                            IceConnectionState::New => "new",
                            IceConnectionState::Checking => "checking",
                            IceConnectionState::Connected => "connected",
                            IceConnectionState::Completed => "completed",
                            IceConnectionState::Disconnected => "disconnected",
                        };
                        peer.metrics.protocol = match peer.path.current() {
                            Some((0, _)) => "udp",
                            Some(_) => "tcp",
                            None => "",
                        };
                        out.events.push(Event::IceStateChanged {
                            peer: id.to_string(),
                            connected: peer.connected,
                            state: peer.metrics.ice_state,
                            protocol: peer.metrics.protocol,
                        });
                    }
                    RtcEvent::RawPacket(raw) => match *raw {
                        RawPacket::RtpTx(header, bytes) => {
                            #[cfg(test)]
                            peer.tap
                                .push(crate::proving::Tapped::new(true, &header, &bytes));
                            if let Some(seq) = header.ext_vals.transport_cc {
                                peer.highest_twcc = omnirtc_core::numbering::extend(
                                    Some(peer.highest_twcc),
                                    seq.into(),
                                    16,
                                );
                                peer.bwe.on_sent(seq, bytes.len(), now);
                            }
                        }
                        RawPacket::RtcpRx(Rtcp::Twcc(feedback)) => {
                            let epoch = now;
                            let results: Vec<_> = feedback
                                .into_iter(epoch, peer.highest_twcc.into())
                                .map(|(seq, _, at)| {
                                    let arrival =
                                        at.map(|at| at.duration_since(epoch).as_micros() as i64);
                                    (*seq as u16, arrival)
                                })
                                .collect();
                            peer.bwe.on_feedback(results, now);
                        }
                        #[cfg(test)]
                        RawPacket::RtpRx(header, payload) => peer
                            .tap
                            .push(crate::proving::Tapped::received(&header, &payload)),
                        _ => {}
                    },
                    RtcEvent::PeerStats(stats) => {
                        peer.totals(stats.timestamp, stats.peer_bytes_rx, stats.peer_bytes_tx);
                        peer.metrics.loss =
                            [stats.ingress_loss_fraction, stats.egress_loss_fraction]
                                .into_iter()
                                .flatten()
                                .reduce(f32::max);
                        peer.metrics.rtt_ms = stats.rtt.map(|rtt| rtt.as_millis() as u64);
                        peer.metrics.downlink_estimate_bps = peer.bwe.estimate_bps();
                    }
                    RtcEvent::MediaAdded(media) => {
                        if media.direction.is_receiving() {
                            peer.publishes(media.mid, media.kind != MediaKind::Audio);
                            self.changed = true;
                        }
                    }
                    RtcEvent::MediaChanged(change) => {
                        if !change.direction.is_receiving() {
                            self.changed |= peer.inbound.remove(&change.mid).is_some();
                        } else if let Some(video) = peer
                            .rtc
                            .media(change.mid)
                            .map(|media| media.kind().is_video())
                        {
                            peer.publishes(change.mid, video);
                            self.changed = true;
                        }
                    }
                    RtcEvent::KeyframeRequest(request) => keyframes.extend(
                        peer.subscriptions
                            .iter()
                            .find(|(_, sub)| sub.mid == request.mid)
                            .map(|(source, sub)| {
                                (source.clone(), sub.forward.current().unwrap_or(0))
                            }),
                    ),
                    RtcEvent::RtpPacket(packet) => {
                        let stream = peer
                            .rtc
                            .direct_api()
                            .stream_rx(&packet.header.ssrc)
                            .map(|stream| (stream.mid(), stream.rid()));
                        if let Some((mid, rid)) = stream {
                            let layer = rank(rid.as_deref());
                            peer.rids.insert((mid, layer), rid);
                            let mut packet = packet;
                            packet.header.ext_vals.rid = rid;
                            arrived.push((mid, packet));
                        }
                    }
                    _ => {}
                },
                Err(error) => {
                    tracing::debug!(%error, "str0m poll failed");
                    break;
                }
            }
        }
        for ((publisher, generation, mid), layer) in keyframes {
            if let Some(peer) = self
                .peers
                .get_mut(&publisher)
                .filter(|p| p.generation == generation)
            {
                peer.request_keyframe(mid, layer, now);
            }
        }
    }

    /// Fan one published packet out to everyone who takes it.
    fn route(
        &mut self,
        publisher: &str,
        mid: Mid,
        packet: RtpPacket,
        now: Instant,
        out: &mut Out,
        touched: &mut HashSet<String>,
    ) {
        let permissions = self.permissions.get(publisher).copied().unwrap_or_default();
        let Some(peer) = self.peers.get_mut(publisher) else {
            return;
        };
        let Some(&kind) = peer.inbound.get(&mid) else {
            return;
        };
        // Padding used for probing carries nothing.
        if packet.payload.is_empty() {
            return;
        }
        if !permissions.allows(kind) {
            if peer
                .blocked_notice
                .get(&kind)
                .is_none_or(|at| now.duration_since(*at) > Duration::from_secs(2))
            {
                peer.blocked_notice.insert(kind, now);
                out.events.push(Event::Blocked {
                    peer: publisher.to_string(),
                    kind,
                });
            }
            return;
        }
        let Some(params) = peer
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|params| params.pt() == packet.header.payload_type)
            .copied()
        else {
            return;
        };
        // A screen sender exists on every connection; it is offered to others once used.
        if kind == TrackKind::Screen && peer.screens_live.insert(mid) {
            self.changed = true;
        }
        if peer.seen.insert((kind, "in")) {
            out.events.push(Event::FirstMedia {
                peer: publisher.to_string(),
                kind,
                direction: "in",
            });
        }
        let source = (publisher.to_string(), peer.generation, mid);
        if kind == TrackKind::Audio {
            self.route_audio(source, packet, params, now, out, touched);
        } else {
            self.route_video(source, kind, packet, params, now, out, touched);
        }
    }

    fn route_audio(
        &mut self,
        source: Publication,
        packet: RtpPacket,
        params: PayloadParams,
        now: Instant,
        out: &mut Out,
        touched: &mut HashSet<String>,
    ) {
        if let Some(level) = packet.header.ext_vals.audio_level {
            let voice = packet.header.ext_vals.voice_activity.unwrap_or(true);
            self.speakers
                .observe(&source.0, level.unsigned_abs().min(127), voice, now);
        }
        let Some(publisher) = self.peers.get_mut(&source.0) else {
            return;
        };
        publisher.traffic.bytes[0] += packet.payload.len() as u64;
        let level_known = packet.header.ext_vals.audio_level.is_some();
        let seq = *packet.seq_no;
        // Redundant payloads are taken apart here; lost frames are recovered from the copies.
        let frames = if params.spec().codec == Codec::Unknown {
            red::parse(&packet.payload, seq, packet.header.timestamp).unwrap_or_default()
        } else {
            vec![Frame {
                seq,
                timestamp: packet.header.timestamp,
                data: packet.payload,
            }]
        };
        let mut microphone = publisher.audio.remove(&source.2).unwrap_or_default();
        microphone.levelled |= level_known;
        let fresh: Vec<Frame> = frames
            .into_iter()
            .filter(|frame| microphone.history.insert(frame.clone()))
            .collect();
        for frame in &fresh {
            microphone.measure(&frame.data, now);
        }
        // Who is speaking, for the listeners who get speakers only.
        let talking = if self.peers.values().any(|p| !p.listening.plan.everyone) {
            self.speakers.current(now)
        } else {
            Vec::new()
        };
        for (id, listener) in &mut self.peers {
            if *id == source.0 || fresh.is_empty() {
                continue;
            }
            let Some(mid) = listener.subscriptions.get(&source).map(|sub| sub.mid) else {
                continue;
            };
            let Some(media) = listener
                .rtc
                .media(mid)
                .filter(|m| m.direction().is_sending())
            else {
                continue;
            };
            let accepted = media.remote_pts().to_vec();
            let config = listener.rtc.codec_config();
            let pt_of = |codec: Codec| {
                config
                    .params()
                    .iter()
                    .find(|p| p.spec().codec == codec && accepted.contains(&p.pt()))
                    .map(|p| p.pt())
            };
            let Some(opus) = pt_of(Codec::Opus) else {
                continue;
            };
            let red_pt = listener.red_mids.contains(&mid).then(|| RED_PT.into());
            let plan = listener.listening.plan;
            let taken = plan.everyone || !microphone.levelled || {
                let others: Vec<&str> = talking
                    .iter()
                    .map(|s| s.peer.as_str())
                    .filter(|peer| peer != id)
                    .collect();
                listener.listening.takes(&source.0, &others)
            };
            let copies = listener.listening.repeats(
                listener.bwe.loss(),
                listener.bwe.longest_burst(),
                listener.bwe.congested(now),
                listener.bwe.queue_ms(),
                now,
            );
            for frame in &fresh {
                let Some(sub) = listener.subscriptions.get_mut(&source) else {
                    break;
                };
                let primary = frame.seq == seq;
                let marker = primary && packet.header.marker;
                let ext = ExtensionValues {
                    audio_level: packet.header.ext_vals.audio_level.filter(|_| primary),
                    voice_activity: packet.header.ext_vals.voice_activity.filter(|_| primary),
                    ..ExtensionValues::default()
                };
                // Only packets of one plain frame can share; others go on as they are.
                let shares = plan.frames > 1 && opus::single_ticks(&frame.data).is_some();
                if taken && shares {
                    let ready =
                        sub.bundle
                            .push(plan.frames, frame, marker, ext, packet.timestamp, now);
                    for packed in ready {
                        send_packed(listener, &source, mid, packed, now);
                    }
                    continue;
                }
                if let Some(packed) = sub.bundle.flush() {
                    send_packed(listener, &source, mid, packed, now);
                }
                let Some(sub) = listener.subscriptions.get_mut(&source) else {
                    break;
                };
                if !taken {
                    sub.forward.drop_audio(frame.seq);
                    continue;
                }
                let (out_seq, timestamp) = sub.forward.audio(frame.seq, frame.timestamp, now);
                let (pt, payload) = match red_pt {
                    Some(red_pt) => (
                        red_pt,
                        red::build(*opus, frame, &microphone.history, &copies),
                    ),
                    None => (opus, frame.data.clone()),
                };
                listener.traffic.bytes[2] += payload.len() as u64;
                listener.write(
                    Queued {
                        source: source.clone(),
                        mid,
                        pt,
                        seq: out_seq,
                        timestamp,
                        marker,
                        ext,
                        received_at: packet.timestamp,
                        payload,
                    },
                    false,
                );
            }
            if listener.seen.insert((TrackKind::Audio, "out")) {
                out.events.push(Event::FirstMedia {
                    peer: id.clone(),
                    kind: TrackKind::Audio,
                    direction: "out",
                });
            }
            touched.insert(id.clone());
        }
        if let Some(publisher) = self.peers.get_mut(&source.0) {
            publisher.audio.insert(source.2, microphone);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_video(
        &mut self,
        source: Publication,
        kind: TrackKind,
        packet: RtpPacket,
        params: PayloadParams,
        now: Instant,
        out: &mut Out,
        touched: &mut HashSet<String>,
    ) {
        let codec = params.spec().codec;
        let info = match codec {
            Codec::Vp8 => parse_vp8(&packet.payload),
            Codec::H264 => parse_h264(&packet.payload),
            // Forwarded as one layer, so there is nothing to wait for.
            _ => Some(VideoInfo {
                frame_start: true,
                keyframe: true,
                ..VideoInfo::default()
            }),
        };
        let Some(info) = info else { return };
        let layer = rank(packet.header.ext_vals.rid.as_deref());
        let Some(publisher) = self.peers.get_mut(&source.0) else {
            return;
        };
        publisher.traffic.bytes[1] += packet.payload.len() as u64;
        publisher
            .meters
            .entry((source.2, layer))
            .or_insert_with(|| LayerMeter::new(now))
            .add(info.tid, packet.payload.len(), packet.header.timestamp, now);
        // Kept so that a keyframe whose first packet comes last (reordered or resent) is still
        // whole for a listener who starts on it.
        let arrived = Recent {
            seq: *packet.seq_no,
            timestamp: packet.header.timestamp,
            marker: packet.header.marker,
            info,
            payload: packet.payload.clone(),
        };
        let recent = publisher.recent.entry((source.2, layer)).or_default();
        recent.push_back(arrived.clone());
        if recent.len() > RECENT {
            recent.pop_front();
        }
        let mut rest: Vec<Recent> = recent
            .iter()
            .filter(|r| r.timestamp == arrived.timestamp && r.seq > arrived.seq)
            .cloned()
            .collect();
        rest.sort_by_key(|r| r.seq);
        let mut wanted = HashSet::new();
        for (id, listener) in &mut self.peers {
            if *id == source.0 {
                continue;
            }
            let Some(mid) = listener.subscriptions.get(&source).map(|sub| sub.mid) else {
                continue;
            };
            let Some(pt) = listener
                .rtc
                .codec_config()
                .match_params(params)
                .map(|p| p.pt())
            else {
                continue;
            };
            if !listener
                .rtc
                .media(mid)
                .is_some_and(|m| m.direction().is_sending() && m.remote_pts().contains(&pt))
            {
                continue;
            }
            let Some(sub) = listener.subscriptions.get_mut(&source) else {
                continue;
            };
            let before = sub.forward.current();
            let mut numbered = Vec::new();
            numbered.extend(
                sub.forward
                    .video(
                        Incoming {
                            rank: layer,
                            seq: arrived.seq,
                            timestamp: arrived.timestamp,
                            info,
                        },
                        now,
                    )
                    .map(|out| (out, &arrived)),
            );
            if before != Some(layer) && sub.forward.current() == Some(layer) {
                for earlier in &rest {
                    let incoming = Incoming {
                        rank: layer,
                        seq: earlier.seq,
                        timestamp: earlier.timestamp,
                        info: earlier.info,
                    };
                    numbered.extend(sub.forward.video(incoming, now).map(|out| (out, earlier)));
                }
            }
            wanted.extend(sub.forward.keyframe_wanted());
            if numbered.is_empty() {
                continue;
            }
            for (out, from) in numbered {
                let mut payload = from.payload.clone();
                if codec == Codec::Vp8 {
                    rewrite_vp8(&mut payload, &from.info, out.picture_id, out.tl0);
                }
                listener.pacer.push(
                    usize::from(kind != TrackKind::Screen),
                    payload.len() + 40,
                    Queued {
                        source: source.clone(),
                        mid,
                        pt,
                        seq: out.seq,
                        timestamp: out.timestamp,
                        marker: from.marker,
                        ext: ExtensionValues {
                            video_orientation: packet.header.ext_vals.video_orientation,
                            ..ExtensionValues::default()
                        },
                        received_at: packet.timestamp,
                        payload,
                    },
                    now,
                );
            }
            if listener.seen.insert((kind, "out")) {
                out.events.push(Event::FirstMedia {
                    peer: id.clone(),
                    kind,
                    direction: "out",
                });
            }
            touched.insert(id.clone());
        }
        if let Some(publisher) = self.peers.get_mut(&source.0) {
            for layer in wanted {
                publisher.request_keyframe(source.2, layer, now);
            }
        }
    }

    /// Fit each subscriber's video into what its downlink carries.
    fn allocate(&mut self, now: Instant) {
        if let Some(loudest) = self.speakers.current(now).into_iter().next() {
            self.speaker = Some((loudest.peer, now));
        }
        let speaker = self
            .speaker
            .as_ref()
            .filter(|(_, at)| now.duration_since(*at) < SPEAKER_STICKS)
            .map(|(id, _)| id.clone());
        // What every publication costs, layer by layer.
        let mut costs: HashMap<Publication, (bool, Vec<(Layer, u64)>)> = HashMap::new();
        for (id, peer) in &mut self.peers {
            peer.meters.retain(|_, meter| meter.alive(now));
            for &mid in peer.inbound.keys() {
                let mut options = Vec::new();
                let newest = (0..3)
                    .filter_map(|spatial| peer.meters.get(&(mid, spatial)))
                    .map(LayerMeter::last)
                    .max();
                for spatial in 0..3 {
                    if let Some(meter) = peer.meters.get(&(mid, spatial))
                        && newest.is_some_and(|newest| meter.flows(newest))
                    {
                        options.extend(
                            meter.costs().into_iter().map(|(temporal, bps)| {
                                (Layer { spatial, temporal }, bps * 21 / 20)
                            }),
                        );
                    }
                }
                if !options.is_empty() {
                    let favoured = peer.spotlight || speaker.as_deref() == Some(id);
                    costs.insert((id.clone(), peer.generation, mid), (favoured, options));
                }
            }
        }
        let talking: HashSet<String> = self
            .speakers
            .current(now)
            .into_iter()
            .map(|s| s.peer)
            .collect();
        // Every open microphone: whether it is spoken into, and what its sound costs.
        let microphones: HashMap<Publication, (bool, u64)> = self
            .peers
            .iter()
            .flat_map(|(id, peer)| {
                let talking = &talking;
                peer.audio
                    .iter()
                    .filter(|(_, mic)| mic.sending(now))
                    .map(move |(&mid, mic)| {
                        let spoken = !mic.levelled || talking.contains(id);
                        ((id.clone(), peer.generation, mid), (spoken, mic.bps as u64))
                    })
            })
            .collect();
        let mut keyframes = Vec::new();
        for listener in self.peers.values_mut() {
            let heard: Vec<(bool, u64)> = listener
                .subscriptions
                .keys()
                .filter_map(|source| microphones.get(source).copied())
                .collect();
            // With no microphone open there is nothing to ration, whatever the last plan was.
            let plan = if heard.is_empty() {
                Plan::default()
            } else {
                let spoken: Vec<u64> = heard.iter().filter(|m| m.0).map(|m| m.1).collect();
                let room = listener.bwe.estimate_bps() * 9 / 10;
                listener.listening.update(
                    room,
                    heard.len(),
                    &spoken,
                    listener.bwe.loss() > 0.03,
                    now,
                );
                listener.listening.plan
            };
            let sources: Vec<Source<Publication>> = listener
                .subscriptions
                .iter()
                .filter(|(_, sub)| sub.kind != TrackKind::Audio)
                .filter_map(|(source, sub)| {
                    let (favoured, options) = costs.get(source)?;
                    let priority = match sub.kind {
                        TrackKind::Screen => Priority::Share,
                        _ if *favoured => Priority::Speaker,
                        _ => Priority::Camera,
                    };
                    Some(Source {
                        key: source.clone(),
                        priority,
                        options: options.clone(),
                    })
                })
                .collect();
            // Leave room for voice (with its copies) and for resending what gets lost.
            let video =
                (listener.bwe.estimate_bps() as f32 * 0.9 / (1.0 + listener.bwe.loss())) as u64;
            // Where voice is rationed, count it with its packet headers. Voices that already share
            // packets to get through leave nothing for pictures.
            let voice = match plan.everyone {
                true => listener.metrics.audio_out_bps,
                false => plan.cost_bps.max(listener.metrics.audio_out_bps),
            };
            let budget = match plan.frames {
                1 => video.saturating_sub(voice),
                _ => 0,
            };
            let picks = listener.allocator.allocate(&sources, budget, now);
            // With no voice and every picture paused nothing is sent at all, and the estimate has
            // nothing to grow on: after a while the cheapest one goes anyway.
            let idle = heard.is_empty() && picks.iter().all(|p| p.1.is_none());
            listener.idle_since = idle.then(|| listener.idle_since.unwrap_or(now));
            let waited = listener
                .idle_since
                .is_some_and(|at| now.saturating_duration_since(at) >= TRIAL_AFTER);
            let trial = sources
                .iter()
                .filter(|_| waited && self.pause_cameras)
                .min_by_key(|s| s.options[0].1)
                .map(|s| (s.key.clone(), s.options[0].0));
            for (source, mut layer) in picks {
                let Some(sub) = listener.subscriptions.get_mut(&source) else {
                    continue;
                };
                if let Some((_, cheapest)) = trial.as_ref().filter(|t| t.0 == source) {
                    layer = Some(*cheapest);
                }
                if layer.is_none() && !self.pause_cameras {
                    layer = sources
                        .iter()
                        .find(|s| s.key == source)
                        .map(|s| s.options[0].0);
                }
                sub.forward.set_want(layer);
                if let Some(wanted) = sub.forward.keyframe_wanted() {
                    keyframes.push((source, wanted));
                }
            }
        }
        for ((publisher, generation, mid), layer) in keyframes {
            if let Some(peer) = self
                .peers
                .get_mut(&publisher)
                .filter(|p| p.generation == generation)
            {
                peer.request_keyframe(mid, layer, now);
            }
        }
    }

    fn report_speakers(&mut self, now: Instant, out: &mut Out) {
        if self
            .last_speakers
            .as_ref()
            .is_some_and(|(at, _)| now.duration_since(*at) < SPEAKERS_EVERY)
        {
            return;
        }
        let speakers = self.speakers.current(now);
        let mut names: Vec<String> = speakers.iter().map(|s| s.peer.clone()).collect();
        names.sort();
        let changed = self
            .last_speakers
            .as_ref()
            .map_or(!names.is_empty(), |(_, before)| *before != names);
        self.last_speakers = Some((now, names));
        if changed {
            out.events.push(Event::ActiveSpeakers { speakers });
        }
    }
}

/// Send frames that waited too long for company. Returns whether anything left.
fn flush_voices(peer: &mut Peer, now: Instant) -> bool {
    let frames = peer.listening.plan.frames;
    let overdue: Vec<(Publication, Mid, Packed)> = peer
        .subscriptions
        .iter_mut()
        .filter(|(_, sub)| sub.bundle.overdue(frames, now))
        .filter_map(|(source, sub)| Some((source.clone(), sub.mid, sub.bundle.flush()?)))
        .collect();
    let any = !overdue.is_empty();
    for (source, mid, packed) in overdue {
        send_packed(peer, &source, mid, packed, now);
    }
    any
}

/// Put several frames on the wire as one packet, repeating the one before if the link loses
/// packets and has the room.
fn send_packed(listener: &mut Peer, source: &Publication, mid: Mid, packed: Packed, now: Instant) {
    let red_pt = listener.red_mids.contains(&mid).then(|| RED_PT.into());
    let Some(media) = listener.rtc.media(mid) else {
        return;
    };
    let accepted = media.remote_pts().to_vec();
    let Some(opus_pt) = listener
        .rtc
        .codec_config()
        .params()
        .iter()
        .find(|p| p.spec().codec == Codec::Opus && accepted.contains(&p.pt()))
        .map(|p| p.pt())
    else {
        return;
    };
    let copy = listener.bwe.loss() > 0.02 && listener.listening.copies > 0;
    let Some(sub) = listener.subscriptions.get_mut(source) else {
        return;
    };
    let (seq, timestamp) = packed.number(&mut sub.forward, now);
    let repeated = sub.bundle.repeat(*opus_pt, seq, &packed.frame, copy);
    let (pt, payload) = match (red_pt, repeated) {
        (Some(red_pt), Some(payload)) => (red_pt, payload),
        _ => (opus_pt, packed.frame.data),
    };
    listener.traffic.bytes[2] += payload.len() as u64;
    listener.write(
        Queued {
            source: source.clone(),
            mid,
            pt,
            seq,
            timestamp,
            marker: packed.marker,
            ext: packed.ext,
            received_at: packed.received_at,
            payload,
        },
        false,
    );
}
