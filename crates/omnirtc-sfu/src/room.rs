//! One room: moves every published packet to the peers that should get it. No sockets; time
//! and datagrams come in, datagrams and events go out.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use omnirtc_core::allocator::{Layer, Priority, Source};
use omnirtc_core::bwe::BandwidthController;
use omnirtc_core::fec;
use omnirtc_core::opus;
use omnirtc_core::pacer::Pacer;
use omnirtc_core::path::{KEEPALIVE, is_binding_success, parse_binding_request};
use omnirtc_core::ration::Plan;
use omnirtc_core::red::{self, Frame};
use omnirtc_core::repair::{Priority as Repair, Purpose};
use omnirtc_core::request::Arrived;
use omnirtc_core::video::{VideoInfo, parse_av1, parse_h264, parse_vp8, rewrite_vp8};
use str0m::format::{Codec, PayloadParams};
use str0m::media::{MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::rtp::rtcp::{Rtcp, Twcc};
use str0m::rtp::{ExtensionValues, RawPacket, RtpPacket};
use str0m::{Event as RtcEvent, IceConnectionState, Input, Output};

use crate::forward::Incoming;
use crate::meter::{LayerMeter, Speakers};
use crate::peer::{
    Parity, Path, Peer, PeerMetrics, Pending, Publication, Queued, RECENT, RECENT_SCREEN, RED_PT,
    Recent, protocol_code,
};
use crate::protect;
use crate::rewind::{self, CN_PT, HELD};
use crate::voices::{Listening, Packed};
use crate::{Error, Event, Permissions, Result, TrackKind};

/// A larger RTP payload is not forwarded. str0m 0.16 writes a packet into 2000 bytes and panics
/// when it does not fit; this leaves room for header extensions, padding, the number a resend
/// carries, and the wrappers of redundant audio and parity. A browser sends about 1200.
pub(crate) const MAX_PAYLOAD: usize = 1_500;
/// Video is paced no slower than this, whatever the estimate says.
const PACE_FLOOR: u64 = 300_000;
/// A screen gets AV1 back this long after the last who could not play it left, not at once: a
/// listener that comes and goes must not flip everyone's codec each time.
const AV1_BACK_AFTER: Duration = Duration::from_secs(30);
/// A link estimated below this keeps the voice its room while a screen keyframe is sent.
const VOICE_ROOM_BELOW: u64 = 800_000;
/// The cameras wait at most this long for a screen keyframe, and then have as long to themselves.
const HOLD_FOR: Duration = Duration::from_secs(3);
/// A screen goes to a sharper quality only where the room it has carries that one's keyframe within
/// this. Until the keyframe is through the screen stands still, and one that takes longer than
/// `PATIENCE` is thrown away for nothing.
const SWITCH_WITHIN: u64 = 3;
/// In an emergency a link estimated below this is left to resends: parity sent ahead takes more
/// of it than what it saves is worth.
const EMERGENCY_PARITY_FROM: u64 = 1_200_000;

/// Parity packets per two packets of video for this listener now (see [`fec::halves`]). A link
/// estimated below the pacing floor is full: anything more only waits.
fn parity_for(bwe: &BandwidthController, emergency: bool, now: Instant) -> usize {
    // Heavy random loss reads as a full link too, and in an emergency is not taken for one.
    let full = match emergency {
        true => bwe.estimate_bps() < EMERGENCY_PARITY_FROM,
        false => bwe.congested(now) || bwe.estimate_bps() < PACE_FLOOR,
    };
    match fec::halves(bwe.loss(), full) {
        // One parity packet per packet leaves half the frames short at such loss.
        2 if emergency && bwe.loss() > 0.35 => 4,
        halves => halves,
    }
}

/// A datagram to put on the network.
#[derive(Debug, Clone)]
pub struct Datagram {
    pub protocol: Protocol,
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub payload: Vec<u8>,
}

/// Feedback statuses read for one peer in one poll, several times what can still be matched to a
/// packet sent. It is also the most a browser remembers, so no report of one is ever larger.
const STATUSES_PER_POLL: usize = 1 << 15;
/// A report counts as at least this many: reading even an empty one costs a pass over what is
/// remembered of the link, so this allows 32 reports a poll, where a browser sends one or two.
const LEAST_STATUSES: usize = 1 << 10;

/// Whether there is room left in this poll's `budget` for a report claiming `count` statuses.
fn afford(budget: &mut usize, count: u16) -> bool {
    let Some(left) = budget.checked_sub(usize::from(count).max(LEAST_STATUSES)) else {
        return false;
    };
    *budget = left;
    true
}

/// What a feedback report says of each packet: `(number, arrival in µs, or lost)`. `None` for one
/// the stack cannot read: its iterator panics on some, such as a status of the reserved value.
/// Reading changes nothing but the report itself, so nothing is left half done.
fn reported(feedback: Twcc, highest: u64, now: Instant) -> Option<Vec<(u16, Option<i64>)>> {
    std::panic::catch_unwind(move || {
        feedback
            .into_iter(now, highest.into())
            .map(|(seq, _, at)| {
                let arrival = at.map(|at| at.duration_since(now).as_micros() as i64);
                (*seq as u16, arrival)
            })
            .collect()
    })
    .ok()
}

/// Numbers one peer's requests are looked up for in one poll: each one not kept costs a walk over
/// all that is. Several bursts of loss fit, and a receiver asks again for what is still missing.
const REPAIRS_PER_POLL: usize = 256;

/// The requests worth looking up: each once, the newest if there are too many, in the order asked.
fn worth_repairing(mut asked: Vec<(Mid, u16)>) -> Vec<(Mid, u16)> {
    let mut seen = HashSet::new();
    asked.reverse();
    asked.retain(|request| seen.len() < REPAIRS_PER_POLL && seen.insert(*request));
    asked.reverse();
    asked
}

/// Answer requests for covered packets, each with parity over that packet alone.
fn repair(peer: &mut Peer, asked: Vec<(Mid, u16)>, now: Instant) {
    // A request repeated within a round trip is for something that may still be on its way, and
    // is waited for.
    let wait = Duration::from_millis(peer.metrics.rtt_ms.map_or(100, |rtt| rtt.max(100)));
    for (mid, seq) in worth_repairing(asked) {
        let link = peer.link_bps();
        let Some((source, sub)) = peer.subscriptions.iter_mut().find(|(_, s)| s.mid == mid) else {
            continue;
        };
        let Some(payload) = peer.protection.repair(mid, seq, wait, now) else {
            continue;
        };
        // A resend by another name, so it is paid for like one.
        let bytes = payload.len() + 40;
        peer.budget.set_link(link);
        if !peer.budget.ask(Purpose::Resend, Repair::Base, bytes, now) {
            if peer.protection.refused(mid, seq) {
                peer.budget.refused_again(bytes);
            }
            continue;
        }
        let Some(first) = sub.forward.reserve(1) else {
            continue;
        };
        let plan = Parity {
            source: source.clone(),
            mid,
            pt: protect::RED_PT.into(),
            timestamp: sub.forward.sent_timestamp(),
            received_at: now,
            class: usize::from(sub.kind != TrackKind::Screen),
        };
        #[cfg(test)]
        {
            let ssrc = peer.ssrc_of(mid);
            peer.repairs.insert((ssrc, first as u16));
        }
        queue_parity(&mut peer.pacer, &plan, first, payload, now);
    }
}

fn queue_parity(
    pacer: &mut Pacer<Queued>,
    about: &Parity,
    seq: u64,
    payload: Vec<u8>,
    now: Instant,
) {
    pacer.push_front(
        about.class,
        payload.len() + 40,
        Queued {
            source: about.source.clone(),
            mid: about.mid,
            pt: about.pt,
            seq,
            timestamp: about.timestamp,
            marker: false,
            ext: ExtensionValues::default(),
            received_at: about.received_at,
            // A receiver misses the number if the parity is lost, so it is answered for too.
            priority: Repair::Base,
            payload,
            covered: false,
        },
        now,
    );
}

/// Queue parity that has become ready, right behind what it covers.
fn push_parity(
    pacer: &mut Pacer<Queued>,
    ready: Vec<(protect::Plan<Parity>, Vec<Vec<u8>>)>,
    now: Instant,
) {
    for (plan, payloads) in ready {
        // Last first, since each goes to the front.
        for (i, payload) in payloads.into_iter().enumerate().rev() {
            queue_parity(pacer, &plan.template, plan.first + i as u64, payload, now);
        }
    }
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
/// A downlink losing more than this is lossy (see `Peer::lossy`). One losing more than it can make
/// good gets the small camera layers only: a frame of one packet usually arrives whole and one of
/// several then does not, and a picture that moves beats a sharp one that stands. What it can make
/// good is a matter of how often a lost packet can be sent again in time, see `lossy_from`, and is
/// never less than this. A single gap, as at a move or an outage, is not counted: it takes small
/// frames just the same.
const LOSSY_FROM: f32 = 0.15;
/// It gets the large ones back once it has lost less than this part of the limit for `CALM` on
/// end: bad links lose in bouts, and every change of layer costs a keyframe.
const LOSSY_UNTIL: f32 = 0.55;
/// A packet sent again within this still has its frame shown before the picture seems to stand.
const IN_TIME: Duration = Duration::from_millis(400);
/// The share of packets that may still be missing after every resend there was time for.
const STILL_MISSING: f32 = 0.01;
/// Past this the large picture freezes more than the small one however quick the resends: measured
/// in Chrome, at 30 % loss and 40 or 80 ms round trip it still did.
const MOST_MADE_GOOD: f32 = 0.25;
const CALM: Duration = Duration::from_secs(4);
/// Video that waited this long for its turn is stale: drop it and start from a new keyframe.
/// The screen waits much longer than a camera: its keyframe takes seconds on a weak link, and
/// one dropped half sent is only asked for again, without end.
const PATIENCE: [Duration; 2] = [Duration::from_secs(5), Duration::from_millis(600)];
/// A screen's keyframe that is on its way is finished: there is no picture until one is whole, and
/// another would have to cross the same link. What queued up behind it has had no chance to leave
/// either, so its patience starts when the keyframe has gone.
const KEYFRAME_PATIENCE: Duration = Duration::from_secs(15);

/// Whether a downlink still counts as lossy: since when it was last seen to be, `None` if not.
/// `loss` is `None` while there is too little feedback to tell; `scattered` leaves out a gap.
fn lossy(
    since: Option<Instant>,
    loss: Option<f32>,
    scattered: f32,
    from: f32,
    now: Instant,
) -> Option<Instant> {
    match since {
        None => (scattered > from).then_some(now),
        // Nothing measured, as just after a change of path, is not calm.
        Some(_) if loss.is_none_or(|loss| loss > from * LOSSY_UNTIL) => Some(now),
        Some(at) => (now.duration_since(at) < CALM).then_some(at),
    }
}

/// The loss a downlink with this round trip makes good by resending: with time for `n` resends a
/// packet is still missing when all `n + 1` sendings were lost. Until the round trip is known
/// only heavier loss than any resending makes good counts: a verdict reached on a guess would
/// be held by the lower mark it is released at.
fn lossy_from(round_trip: Option<Duration>) -> f32 {
    let Some(round_trip) = round_trip else {
        return MOST_MADE_GOOD;
    };
    let resends = (IN_TIME.as_millis() / round_trip.as_millis().max(1)).min(8);
    STILL_MISSING
        .powf(1.0 / (1 + resends) as f32)
        .clamp(LOSSY_FROM, MOST_MADE_GOOD)
}

/// How long nothing at all must have been sent before a paused picture is sent unaffordably. Talk
/// stops for a few seconds all the time, and the picture would be in the way when it resumes.
const TRIAL_AFTER: Duration = Duration::from_secs(10);
/// A picture shown for less than this does not count as sent: what one costs swings by half from
/// second to second, and on an estimate in between it is taken up and dropped over and over,
/// never for long enough to show what the link carries.
const LASTED: Duration = Duration::from_secs(3);

fn rank(rid: Option<&str>) -> u8 {
    match rid {
        Some("h" | "f" | "high" | "full") => 2,
        Some("m" | "mid" | "medium") => 1,
        _ => 0,
    }
}

/// A path heard from this recently still works, whatever the peer is checking besides it.
const PATH_ALIVE: Duration = Duration::from_millis(200);
/// Silent this long, a peer has a hole in its video that no resend fills (they are kept 3 s,
/// counted from before the silence), and a browser asks for the missing packets for about a
/// second before it asks for a keyframe instead.
const HOLE: Duration = Duration::from_millis(2500);

pub struct Room {
    peers: HashMap<String, Peer>,
    permissions: HashMap<String, Permissions>,
    speakers: Speakers,
    local_udp: SocketAddr,
    local_tcp: Option<SocketAddr>,
    /// Whether cameras may be paused to protect voice and screen share on a weak link.
    pause_cameras: bool,
    /// Emergency repair, asked for this room and for every room of the server.
    pub(crate) emergency: bool,
    pub(crate) emergency_everywhere: bool,
    video_parity: bool,
    /// The proving ground's switch for asking what is left when nothing is sent again.
    #[cfg(test)]
    pub(crate) no_resends: bool,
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
            emergency: false,
            emergency_everywhere: false,
            video_parity: false,
            #[cfg(test)]
            no_resends: false,
            generation: 0,
            changed: false,
            last_allocation: None,
            last_speakers: None,
            speaker: None,
        }
    }

    /// Send parity with video to listeners that lose packets and whose browser takes it, so
    /// that less has to be sent again. Off unless turned on, here or by emergency repair.
    pub fn set_video_parity(&mut self, on: bool) {
        self.video_parity = on;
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
        peer.requests
            .set_emergency(self.emergency || self.emergency_everywhere);
        self.peers.insert(id.to_string(), peer);
        self.apply_emergency();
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
        // Joining sets them, so there is nothing to keep for someone who is not here.
        if let Some(entry) = self.permissions.get_mut(id) {
            *entry = permissions;
        }
    }

    /// A spotlighted peer's camera is kept and improved first.
    pub fn set_spotlight(&mut self, id: &str, spotlight: bool) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.spotlight = spotlight;
        }
    }

    /// Spend more on repair, for links losing a quarter of everything and more. Off at first;
    /// takes effect with the next packet, without renegotiating anything.
    pub fn set_emergency_repair(&mut self, on: bool) {
        self.emergency = on;
        self.apply_emergency();
    }

    pub(crate) fn apply_emergency(&mut self) {
        let on = self.emergency || self.emergency_everywhere;
        for peer in self.peers.values_mut() {
            peer.budget.set_emergency(on);
            peer.requests.set_emergency(on);
            peer.metrics.emergency_repair = on;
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

    /// Whether the packet numbered `seq` was parity sent because the peer asked.
    #[cfg(test)]
    pub(crate) fn repaired(&self, id: &str, ssrc: u32, seq: u16) -> bool {
        self.peers
            .get(id)
            .is_some_and(|peer| peer.repairs.contains(&(ssrc, seq)))
    }

    /// The listener rebuilt packet `seq` itself. A browser drops it from its requests, which
    /// str0m, standing in for one here, cannot be told to do; so the room ignores them.
    #[cfg(test)]
    pub(crate) fn rebuilt(&mut self, id: &str, ssrc: u32, seq: u16) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.rebuilt.insert((ssrc, seq));
        }
    }

    /// Make the peer's connection panic the next time it is run.
    #[cfg(test)]
    pub(crate) fn break_peer(&mut self, id: &str) {
        if let Some(peer) = self.peers.get_mut(id) {
            peer.faulty = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn kept_for_resends(&self, id: &str) -> (usize, usize) {
        self.peers.get(id).map_or((0, 0), Peer::kept_for_resends)
    }

    /// What the peer's downlink is believed to carry right now.
    #[cfg(test)]
    pub(crate) fn estimate(&self, id: &str) -> u64 {
        self.peers.get(id).map_or(0, |peer| peer.bwe.estimate_bps())
    }

    /// Loss recently seen on the way to the peer.
    #[cfg(test)]
    pub(crate) fn loss(&self, id: &str) -> f32 {
        self.peers.get(id).map_or(0.0, |peer| peer.bwe.loss())
    }

    #[cfg(test)]
    pub(crate) fn address(&self, id: &str) -> Option<SocketAddr> {
        Some(self.peers.get(id)?.path.current()?.1)
    }

    fn peer(&mut self, id: &str) -> Result<&mut Peer> {
        self.peers
            .get_mut(id)
            .ok_or_else(|| Error::NotFound(format!("media peer {id} not found")))
    }

    pub fn accept_offer(&mut self, id: &str, sdp: &str) -> Result<String> {
        let lacking = self.peers.iter().any(|(other, p)| other != id && p.no_av1);
        let peer = self.peer(id)?;
        peer.without_av1 |= lacking;
        peer.accept_offer(sdp)
    }

    /// The peer is ready to be offered what others publish.
    pub fn subscribe(&mut self, id: &str) -> Result<()> {
        let peer = self.peer(id)?;
        if !peer.offer_accepted {
            return Err(Error::Media(
                "negotiate the initial media connection first".into(),
            ));
        }
        // An offer still on its way serves this request: the same one twice costs a renegotiation.
        peer.again = peer.ready && !peer.offer_in_flight();
        peer.ready = true;
        self.changed = true;
        Ok(())
    }

    pub fn accept_answer(&mut self, id: &str, sdp: &str, now: Instant) -> Result<()> {
        // Not an answer: how long a listener holds a voice (see `rewind`).
        if sdp.starts_with(HELD) {
            let peer = self.peer(id)?;
            for (mid, ms) in rewind::held(sdp) {
                let mid = Mid::from(mid);
                if let Some(sub) = peer.subscriptions.values_mut().find(|sub| sub.mid == mid) {
                    sub.rewind.report(ms, now);
                }
            }
            return Ok(());
        }
        let added = self.peer(id)?.accept_answer(sdp)?;
        self.changed = true;
        for (publisher, generation, mid) in added {
            if let Some(publisher) = self
                .peers
                .get_mut(&*publisher)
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
    ///
    /// A peer no connectivity check has come from may never have got the answer to its offer,
    /// and no offer of ours would make up for that one: it has to join anew.
    pub fn resume(&mut self, id: &str, ufrag: &str) -> Option<Option<Event>> {
        let peer = self
            .peers
            .get_mut(id)
            .filter(|peer| peer.offer_accepted && peer.first_ufrag.as_deref() == Some(ufrag))
            .filter(|peer| peer.path.current().is_some())?;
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
        // The WebRTC stack panics on some datagrams cut short, both reading STUN attributes and
        // decrypting SRTP. One of those must cost that datagram, not the whole room.
        let taken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let receive = Receive::new(protocol, source, destination, payload)
                .map_err(|e| Error::Media(format!("invalid packet: {e}")))?;
            let input = Input::Receive(now, receive);
            // Only checks are put to str0m. Other packets are here because their address passed
            // one; str0m would refuse those from any pair but the one it happened to nominate
            // first.
            if check.is_some() && !peer.rtc.accepts(&input) {
                return Ok(false);
            }
            peer.rtc
                .handle_input(input)
                .map_err(|e| Error::Media(format!("str0m input failed: {e}")))?;
            Ok(true)
        }))
        .unwrap_or_else(|_| Err(Error::Media("the media stack failed on a packet".into())));
        if !matches!(taken, Ok(true)) {
            if let Some(old) = replaced {
                peer.set_remote_ufrag(&old);
            }
            return taken;
        }
        // Back from a silence long enough to have lost video, one way or the other.
        let sending = |peer: &Peer| {
            peer.video_at.is_some_and(|at| {
                peer.heard_at.saturating_duration_since(at) < Duration::from_secs(1)
            })
        };
        if now.saturating_duration_since(peer.heard_at) >= HOLE
            && (peer.unheard_video || sending(peer))
        {
            peer.refresh = true;
            peer.holed = true;
            self.last_allocation = None;
        }
        peer.heard_at = now;
        peer.unheard_video = false;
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
                    // A new port alone, from a rebinding router or a needless restart, is the
                    // same route: what was learned about it, its loss included, still holds.
                    let route = |(code, addr): (u8, SocketAddr)| (code, addr.ip());
                    if before
                        .is_some_and(|before| Some(route(before)) != peer.path.current().map(route))
                    {
                        peer.bwe.path_changed();
                        peer.refresh = true;
                        peer.holed = true;
                        self.last_allocation = None;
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
        self.choose_codecs(now);
        // What waited long enough for an earlier packet goes on without it.
        let mut waited = Vec::new();
        for (id, peer) in &mut self.peers {
            let wait = peer.worth_waiting(now);
            for (&(mid, _), order) in &mut peer.order {
                let mut ready = Vec::new();
                order.expire(now, wait, &mut ready);
                let source: Publication = (id.as_str().into(), peer.generation, mid);
                waited.extend(ready.into_iter().map(|pending| (source.clone(), pending)));
            }
        }
        let mut touched = HashSet::new();
        for (source, pending) in waited {
            self.forward_video(&source, pending, now, out, &mut touched);
        }
        let mut due: Vec<String> = touched.into_iter().collect();
        let mut healed = false;
        for (id, peer) in &mut self.peers {
            if !peer.offer_accepted {
                continue;
            }
            if let Some(offer) = peer.resend_offer(id, Some(now)) {
                out.events.push(offer);
            }
            let flushed = flush_voices(peer, now);
            let held = peer.lossy.is_some() || peer.allocator.holding(now);
            if peer.bwe.healed(peer.want_bps, held, now) {
                peer.lossy = None;
                peer.small_cameras = None;
                peer.allocator.release(now);
                peer.listening.release();
                healed = true;
            }
            // Here, where everything that has arrived is accounted for, not between packets.
            let asked = peer.ask_for_resends(now);
            // The stack makes a handshake's next packet in one poll and lets it out in the next,
            // and names no time for that one: a peer still joining is polled at every tick.
            let joining = !peer.rtc.is_connected();
            if (asked || flushed || joining || !peer.pacer.is_empty() || now >= peer.next_timeout)
                && !due.contains(id)
            {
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
        // What was freed is taken at once.
        if healed {
            self.allocate(now);
        }
        self.drive(due, now, out);
    }

    /// Run the named peers, and everyone their packets reach, until nothing more comes out.
    pub(crate) fn drive(&mut self, mut ids: Vec<String>, now: Instant, out: &mut Out) {
        while let Some(id) = ids.pop() {
            let mut arrived = Vec::new();
            // A panic here is in one peer's connection, so it costs that peer and not the room.
            // Unwind safety: what is changed is that peer, which is thrown away whole, and lists
            // that only ever gain or lose whole entries. Of another peer only a keyframe is asked.
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.pace(&id, now);
                self.poll(&id, now, out, &mut arrived);
            }));
            if ran.is_err() {
                tracing::error!("isolated panic in a media peer; removing it");
                self.remove_peer(&id);
                out.events.push(Event::IceStateChanged {
                    peer: id,
                    connected: false,
                    state: "disconnected",
                    protocol: "",
                });
                continue;
            }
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

    /// Whose screen goes without AV1 just now.
    fn choose_codecs(&mut self, now: Instant) {
        let lacking: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.no_av1)
            .map(|(id, _)| id.clone())
            .collect();
        for (id, peer) in &mut self.peers {
            let before = peer.without_av1;
            if lacking.iter().any(|other| other != id) {
                peer.without_av1 = true;
                peer.lacking_gone = None;
            } else if peer.without_av1 {
                let since = *peer.lacking_gone.get_or_insert(now);
                if now.saturating_duration_since(since) >= AV1_BACK_AFTER {
                    peer.without_av1 = false;
                    peer.lacking_gone = None;
                }
            }
            self.changed |= before != peer.without_av1 && peer.codec_untold();
        }
    }

    fn offer_changes(&mut self, now: Instant, out: &mut Out) {
        self.choose_codecs(now);
        self.changed = false;
        let publications: HashMap<Publication, TrackKind> = self
            .peers
            .iter()
            .flat_map(|(id, peer)| {
                peer.inbound
                    .iter()
                    .filter(|&(mid, &kind)| {
                        kind != TrackKind::Screen || peer.screens_live.contains(mid)
                    })
                    .map({
                        let name: Arc<str> = id.as_str().into();
                        move |(&mid, &kind)| ((name.clone(), peer.generation, mid), kind)
                    })
            })
            .collect();
        let codecs: HashMap<Publication, _> = publications
            .keys()
            .filter_map(|source| {
                let offered = &self.peers.get(&*source.0)?.offered;
                Some((source.clone(), offered.get(&source.2)?.clone()))
            })
            .collect();
        for (id, peer) in &mut self.peers {
            peer.source_codecs.clone_from(&codecs);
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
        #[cfg(test)]
        let resends = !self.no_resends;
        #[cfg(not(test))]
        let resends = true;
        let mut stale = Vec::new();
        let mut dropped = HashSet::new();
        for (class, patience) in PATIENCE.iter().enumerate() {
            let waited = peer.pacer.waiting(class, now);
            // Class 0 is the screen.
            let old = match class {
                0 if peer
                    .pacer
                    .any(0, |packet| packet.priority == Repair::Keyframe) =>
                {
                    waited > KEYFRAME_PATIENCE
                }
                0 => {
                    let since_keyframe = peer
                        .keyframe_left
                        .map(|at| now.saturating_duration_since(at));
                    waited.min(since_keyframe.unwrap_or(waited)) > *patience
                }
                _ => waited > *patience,
            };
            if old {
                for packet in peer.pacer.clear(class) {
                    dropped.insert(packet.mid);
                    stale.push(packet.source);
                }
            }
        }
        peer.protection.clear(&dropped);
        for source in stale.drain(..).collect::<HashSet<_>>() {
            if let Some(subscription) = peer.subscriptions.get_mut(&source) {
                subscription.forward.interrupt();
            }
        }
        let estimate = peer.bwe.estimate_bps();
        // More screen waiting than the link carries in 200 ms is a keyframe, and the link will be
        // busy with it for a while, so video goes a little under it. On a link this narrow the
        // voice is a third of it, and video goes under what the voice leaves: at more than that
        // the voice waits in the queue behind it. A wider link has to take the keyframe in time.
        let rate = if peer.pacer.queued(0) as u64 * 8 > estimate / 5 {
            let proven = peer.bwe.proven_bps() * 9 / 10;
            match estimate < VOICE_ROOM_BELOW {
                true => proven
                    .saturating_sub(peer.voice_wire_bps)
                    .max(peer.camera_bps),
                false => proven,
            }
        } else {
            (estimate * 5 / 4).max(PACE_FLOOR)
        };
        // The shared screen is what a class needs. On a narrow link that also loses packets a
        // keyframe shared with the cameras does not get through, so nothing is kept for them while
        // it crosses. They take turns, or keyframe after keyframe would hold the cameras for good.
        let crossing = peer
            .pacer
            .any(0, |packet| packet.priority == Repair::Keyframe);
        peer.crossing = peer
            .crossing
            .filter(|at| now.saturating_duration_since(*at) < HOLD_FOR * 2)
            .or(crossing.then_some(now));
        let screens_turn = peer
            .crossing
            .is_some_and(|at| now.saturating_duration_since(at) < HOLD_FOR);
        let keep =
            match estimate < VOICE_ROOM_BELOW && peer.lossy.is_some() && crossing && screens_turn {
                true => 0,
                false => peer.camera_bps,
            };
        let ready = match peer.bwe.unproven_full(now) {
            true => Vec::new(),
            false => peer.pacer.drain(rate, keep, now),
        };
        for packet in ready {
            peer.traffic.bytes[3] += packet.payload.len() as u64;
            let nackable = resends && !packet.covered;
            if packet.priority == Repair::Keyframe
                && peer
                    .subscriptions
                    .get(&packet.source)
                    .is_some_and(|sub| sub.kind == TrackKind::Screen)
            {
                peer.keyframe_left = Some(now);
            }
            peer.write(packet, nackable, now);
        }
    }

    fn poll(&mut self, id: &str, now: Instant, out: &mut Out, arrived: &mut Vec<(Mid, RtpPacket)>) {
        // str0m settles the DTLS role while accepting the first offer.
        let Some(peer) = self.peers.get_mut(id).filter(|peer| peer.offer_accepted) else {
            return;
        };
        #[cfg(test)]
        assert!(!peer.faulty, "a fault made by a test");
        if let Err(error) = peer.rtc.handle_input(Input::Timeout(now)) {
            tracing::debug!(%error, "str0m timeout input failed");
            return;
        }
        let mut keyframes = Vec::new();
        let mut asked: Vec<(Mid, u16)> = Vec::new();
        let mut statuses = STATUSES_PER_POLL;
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
                            let go = peer.sending(&header, &bytes, now);
                            if let Some(seq) = header.ext_vals.transport_cc {
                                peer.highest_twcc = omnirtc_core::numbering::extend(
                                    Some(peer.highest_twcc),
                                    seq.into(),
                                    16,
                                );
                            }
                            if !go {
                                // The datagram came out just before this report of it. Not
                                // told to the bandwidth control, so it is not counted lost.
                                let held = out.datagrams.pop_if(|d| {
                                    d.payload.get(2..4)
                                        == Some(&header.sequence_number.to_be_bytes())
                                        && d.payload.get(8..12) == Some(&header.ssrc.to_be_bytes())
                                });
                                debug_assert!(held.is_some());
                                continue;
                            }
                            #[cfg(test)]
                            peer.tap
                                .push(crate::proving::Tapped::new(true, &header, &bytes));
                            if *header.payload_type == protect::RED_PT {
                                let mid = peer
                                    .rtc
                                    .direct_api()
                                    .stream_tx(&header.ssrc)
                                    .map(|stream| stream.mid());
                                if let Some(mid) = mid {
                                    let ready =
                                        peer.protection.sent(mid, &bytes, header.header_len);
                                    push_parity(&mut peer.pacer, ready, now);
                                }
                            }
                            // The same bytes twice more: whichever arrive later are dropped as
                            // replayed, and nothing waits for a later packet to repair this
                            // one. Its report would tell of either, so it is not counted.
                            if peer.take_again(&header) {
                                // Over TCP nothing is lost, so there is nothing to send again.
                                if let Some(again) = out
                                    .datagrams
                                    .last()
                                    .filter(|d| d.protocol == Protocol::Udp)
                                    .cloned()
                                {
                                    out.datagrams.push(again.clone());
                                    out.datagrams.push(again);
                                }
                            } else if let Some(seq) = header.ext_vals.transport_cc {
                                peer.bwe.on_sent(seq, bytes.len(), now);
                            }
                        }
                        RawPacket::RtcpRx(Rtcp::Nack(nack)) if !peer.protection.mids.is_empty() => {
                            let mid = peer
                                .rtc
                                .direct_api()
                                .stream_tx(&nack.ssrc)
                                .map(|stream| stream.mid());
                            if let Some(mid) = mid {
                                for entry in nack.reports.iter() {
                                    asked.push((mid, entry.pid));
                                    asked.extend(
                                        (0..16)
                                            .filter(|bit| entry.blp >> bit & 1 == 1)
                                            .map(|bit| (mid, entry.pid.wrapping_add(bit + 1))),
                                    );
                                }
                            }
                        }
                        RawPacket::RtcpRx(Rtcp::Twcc(feedback)) => {
                            // A few bytes can claim 65 535 packets.
                            if !afford(&mut statuses, feedback.status_count) {
                                continue;
                            }
                            let Some(results) = reported(feedback, peer.highest_twcc, now) else {
                                continue;
                            };
                            for &(seq, arrival) in &results {
                                if arrival.is_some() {
                                    peer.delivered(seq);
                                }
                            }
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
                        // Downlink loss by our own count: str0m's includes the resends
                        // held back here.
                        // A receiver without that feedback has only str0m's.
                        let egress = stats
                            .egress_loss_fraction
                            .map(|loss| peer.bwe.measured_loss().unwrap_or(loss));
                        peer.metrics.loss = [stats.ingress_loss_fraction, egress]
                            .into_iter()
                            .flatten()
                            .reduce(f32::max);
                        let totals = peer.budget.totals();
                        peer.metrics.resent_bytes = totals.resent_bytes;
                        peer.metrics.copy_bytes = totals.copy_bytes;
                        peer.metrics.parity_bytes = totals.parity_bytes;
                        peer.metrics.capped_bytes = totals.capped_bytes;
                        peer.metrics.repair_percent = peer.budget.percent(now);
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
                            peer.order.retain(|&(mid, _), _| mid != change.mid);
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
                            // A screen's keyframe takes seconds to leave for a slow listener,
                            // which asks all that time. Another made meanwhile would only queue
                            // behind it until both are too old to send.
                            .filter(|(source, sub)| {
                                sub.kind != TrackKind::Screen
                                    || !peer.pacer.any(0, |packet| {
                                        packet.source == **source
                                            && packet.priority == Repair::Keyframe
                                    })
                            })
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
        #[cfg(test)]
        if self.no_resends {
            asked.clear();
        }
        #[cfg(test)]
        let asked: Vec<(Mid, u16)> = asked
            .into_iter()
            .filter(|&(mid, seq)| {
                let ssrc = peer.ssrc_of(mid);
                !peer.rebuilt.contains(&(ssrc, seq))
            })
            .collect();
        repair(peer, asked, now);
        for ((publisher, generation, mid), layer) in keyframes {
            if let Some(peer) = self
                .peers
                .get_mut(&*publisher)
                .filter(|p| p.generation == generation)
            {
                peer.request_keyframe(mid, layer, now);
            }
        }
    }

    /// Fan one published packet out to everyone who takes it.
    pub(crate) fn route(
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
        // Padding used for probing carries nothing. What is too large to send goes no further.
        if packet.payload.is_empty() || packet.payload.len() > MAX_PAYLOAD {
            let source = (publisher.into(), peer.generation, mid);
            self.pass_over(&source, &packet);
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
        let source: Publication = (publisher.into(), peer.generation, mid);
        if kind == TrackKind::Audio {
            self.route_audio(source, packet, params, now, out, touched);
        } else {
            self.route_video(source, kind, packet, params, now, out, touched);
        }
    }

    /// A packet that goes no further still has its place among the camera's numbers.
    fn pass_over(&mut self, source: &Publication, packet: &RtpPacket) {
        if let Some(peer) = self.peers.get_mut(&*source.0)
            && let Some(order) = peer.order.get_mut(&(source.2, *packet.header.ssrc))
        {
            order.skip(*packet.seq_no, Instant::now());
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
        let Some(publisher) = self.peers.get_mut(&*source.0) else {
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
        // The frame the packet was sent for, after any copies it brought.
        if let Some(frame) = frames.last() {
            let repairs = publisher.voice_channel == Some(true) || red::carries_repair(&frame.data);
            publisher.voice_channel = Some(repairs);
        }
        let mut microphone = publisher.audio.remove(&source.2).unwrap_or_default();
        microphone
            .timing
            .arrived(*packet.seq_no, packet.header.timestamp, packet.timestamp);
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
            if **id == *source.0 || fresh.is_empty() {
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
            let accepted = media.remote_pts();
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
            let congested = listener.bwe.congested(now);
            let unsettled =
                congested || listener.bwe.queue_ms() > 40.0 || listener.bwe.loss() > 0.03;
            let forgets = listener.cn_mids.contains(&mid);
            let plan = listener.listening.plan;
            let taken = plan.everyone || !microphone.levelled || microphone.channel || {
                let others: Vec<&str> = talking
                    .iter()
                    .map(|s| s.peer.as_str())
                    .filter(|peer| peer != id)
                    .collect();
                listener.listening.takes(&source.0, &others)
            };
            listener.listening.link(listener.link_bps());
            let mut copies = listener.listening.repeats(
                listener.bwe.loss(),
                listener.bwe.longest_burst(),
                congested,
                listener.budget.emergency(),
                listener.bwe.queue_ms(),
                now,
            );
            listener.thrice =
                listener
                    .listening
                    .thrice(listener.bwe.scattered_loss(), listener.link_bps(), now);
            if listener.thrice {
                Listening::fewer(&mut copies);
            }
            // Nor copies while the first reports are waited for: see `unproven_full`.
            if listener.bwe.unproven_full(now) {
                copies.clear();
            }
            listener.budget.set_link(listener.link_bps());
            // The voice channel plays only its own repairs, so copies of a frame that carries
            // them are for listeners that run without it, as their own voice shows or, until
            // they are heard, their answer says: on a narrow link unused bytes cost speech.
            let plain = listener
                .voice_channel
                .map_or(listener.plain_voice, |channel| !channel);
            for frame in &fresh {
                let copies = match plain || !red::carries_repair(&frame.data) {
                    true => &copies[..],
                    false => &[],
                };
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
                // Only the browser's own buffer forgets: not a voice the client plays itself.
                let forgets = forgets && (plain || !red::carries_repair(&frame.data));
                if unsettled {
                    sub.rewind.queued(now);
                }
                // Numbers for packets of our own come before this frame's.
                let again = match forgets && primary {
                    true => sub
                        .rewind
                        .due(
                            sub.forward.audio_timestamp(frame.timestamp),
                            &microphone.timing,
                            now,
                        )
                        .and_then(|again| {
                            let first = sub.forward.reserve(again.len() as u64 + 1)?;
                            Some((first, again))
                        }),
                    false => None,
                };
                let (out_seq, timestamp) = sub.forward.audio(frame.seq, frame.timestamp, now);
                if forgets && primary {
                    let level = ext.audio_level.map(|level| level.unsigned_abs());
                    sub.rewind.sent(timestamp, level, &frame.data, now);
                }
                if let Some((first, again)) = again {
                    send_again(listener, &source, mid, opus, first, timestamp, again, now);
                }
                listener.budget.media(true, frame.data.len(), now);
                let (pt, payload) = match red_pt {
                    Some(red_pt) => {
                        // Nearest first, as far as the budget goes.
                        let granted: Vec<u64> = microphone
                            .history
                            .copies(frame, copies)
                            .filter(|copy| {
                                listener.budget.ask(
                                    Purpose::Copy,
                                    Repair::Voice,
                                    red::bare_len(&copy.data) + 4,
                                    now,
                                )
                            })
                            .map(|copy| frame.seq - copy.seq)
                            .collect();
                        (
                            red_pt,
                            red::build(*opus, frame, &microphone.history, &granted),
                        )
                    }
                    None => (opus, frame.data.clone()),
                };
                listener.traffic.bytes[2] += payload.len() as u64;
                listener.traffic.voice_packets += 1;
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
                        priority: Repair::Voice,
                        payload,
                        covered: false,
                    },
                    false,
                    now,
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
        if let Some(publisher) = self.peers.get_mut(&*source.0) {
            publisher.audio.insert(source.2, microphone);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_video(
        &mut self,
        source: Publication,
        kind: TrackKind,
        mut packet: RtpPacket,
        params: PayloadParams,
        now: Instant,
        out: &mut Out,
        touched: &mut HashSet<String>,
    ) {
        let codec = params.spec().codec;
        let info = match codec {
            Codec::Vp8 => parse_vp8(&packet.payload),
            Codec::H264 => parse_h264(&packet.payload),
            Codec::Av1 => parse_av1(&packet.payload),
            // Forwarded as one layer, so there is nothing to wait for.
            _ => Some(VideoInfo {
                frame_start: true,
                keyframe: true,
                ..VideoInfo::default()
            }),
        };
        let Some(info) = info else {
            self.pass_over(&source, &packet);
            return;
        };
        let layer = rank(packet.header.ext_vals.rid.as_deref());
        let Some(publisher) = self.peers.get_mut(&*source.0) else {
            return;
        };
        publisher.traffic.bytes[1] += packet.payload.len() as u64;
        publisher.video_at = Some(now);
        let ssrc = *packet.header.ssrc;
        publisher.watch_stream(ssrc, source.2, layer);
        publisher.requests.received(
            ssrc,
            Arrived {
                rank: layer,
                seq: *packet.seq_no,
                timestamp: packet.header.timestamp,
                frame_start: info.frame_start,
                keyframe: info.keyframe,
                tid: info.tid,
                bytes: packet.payload.len(),
            },
            now,
        );
        publisher
            .meters
            .entry((source.2, layer))
            .or_insert_with(|| LayerMeter::new(kind == TrackKind::Screen, now))
            .add(
                info.tid,
                packet.payload.len(),
                packet.header.timestamp,
                // Other codecs are not looked into: every packet of theirs reads as a keyframe.
                kind == TrackKind::Screen
                    && info.keyframe
                    && matches!(codec, Codec::Vp8 | Codec::H264 | Codec::Av1),
                now,
            );
        // Kept so that a keyframe whose first packet comes last (reordered or resent) is still
        // whole for a listener who starts on it.
        let arrived = Recent {
            seq: *packet.seq_no,
            timestamp: packet.header.timestamp,
            marker: packet.header.marker,
            info,
            payload: std::mem::take(&mut packet.payload),
        };
        let pending = Pending {
            kind,
            params,
            layer,
            arrived,
            orientation: packet.header.ext_vals.video_orientation,
            received_at: packet.timestamp,
        };
        let mut ready = Vec::new();
        match kind {
            TrackKind::Camera => {
                let wait = publisher.worth_waiting(now);
                let order = publisher.order.entry((source.2, ssrc)).or_default();
                order.push(pending.arrived.seq, pending, now, &mut ready);
                order.expire(now, wait, &mut ready);
            }
            _ => ready.push(pending),
        }
        for pending in ready {
            self.forward_video(&source, pending, now, out, touched);
        }
    }

    fn forward_video(
        &mut self,
        source: &Publication,
        pending: Pending,
        now: Instant,
        out: &mut Out,
        touched: &mut HashSet<String>,
    ) {
        let Pending {
            kind,
            params,
            layer,
            arrived,
            orientation,
            received_at,
        } = pending;
        let codec = params.spec().codec;
        // Whether someone is to be moved to this layer: only they are sent a keyframe whole.
        let moving_here = self.peers.iter().any(|(id, peer)| {
            **id != *source.0
                && peer
                    .subscriptions
                    .get(source)
                    .is_some_and(|sub| sub.forward.moving_to(layer))
        });
        let Some(publisher) = self.peers.get_mut(&*source.0) else {
            return;
        };
        let recent = publisher.recent.entry((source.2, layer)).or_default();
        recent.push_back(arrived.clone());
        let newest = recent
            .iter()
            .rfind(|r| r.info.keyframe)
            .map(|r| r.timestamp);
        while recent.len() > RECENT
            && (kind != TrackKind::Screen
                || recent.len() > RECENT_SCREEN
                || recent.front().map(|r| r.timestamp) != newest)
        {
            recent.pop_front();
        }
        let mut rest: Vec<Recent> = recent
            .iter()
            .filter(|r| r.timestamp == arrived.timestamp && r.seq > arrived.seq)
            .cloned()
            .collect();
        rest.sort_by_key(|r| r.seq);
        let keyframes: HashSet<u32> = recent
            .iter()
            .filter(|r| r.info.keyframe)
            .map(|r| r.timestamp)
            .collect();
        if arrived.marker && keyframes.contains(&arrived.timestamp) {
            publisher.keyframe_came.insert((source.2, layer), now);
        }
        // This packet completes a keyframe: from there on, for whoever waits for this layer.
        // It copies all that is kept, so it is not made for nobody.
        let of_keyframe = keyframes.contains(&arrived.timestamp);
        let from_whole = match moving_here && of_keyframe {
            true => whole_keyframe(recent, arrived.timestamp),
            false => Vec::new(),
        };
        if kind == TrackKind::Screen && of_keyframe {
            match keyframe_start(recent, arrived.timestamp) {
                None => publisher.keyframe_coming.insert((source.2, layer), now),
                Some(_) => publisher.keyframe_coming.remove(&(source.2, layer)),
            };
        }
        let mut wanted = HashSet::new();
        for (id, listener) in &mut self.peers {
            if **id == *source.0 {
                continue;
            }
            let Some(mid) = listener.subscriptions.get(source).map(|sub| sub.mid) else {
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
            let Some(sub) = listener.subscriptions.get_mut(source) else {
                continue;
            };
            // Parity is for VP8, to a listener that takes it and is losing packets.
            let halves = match codec == Codec::Vp8 && listener.protection.mids.contains(&mid) {
                true => listener.halves,
                false => 0,
            };
            let before = sub.forward.current();
            let mut numbered = Vec::new();
            let moving = sub.forward.moving_to(layer);
            let packets = match moving {
                true => from_whole.as_slice(),
                false => std::slice::from_ref(&arrived),
            };
            for packet in packets {
                let incoming = Incoming {
                    rank: layer,
                    seq: packet.seq,
                    timestamp: packet.timestamp,
                    info: packet.info,
                    whole: moving,
                };
                numbered.extend(sub.forward.video(incoming, now).map(|out| (out, packet)));
            }
            if !moving && before != Some(layer) && sub.forward.current() == Some(layer) {
                for earlier in &rest {
                    let incoming = Incoming {
                        rank: layer,
                        seq: earlier.seq,
                        timestamp: earlier.timestamp,
                        info: earlier.info,
                        whole: false,
                    };
                    numbered.extend(sub.forward.video(incoming, now).map(|out| (out, earlier)));
                }
            }
            wanted.extend(sub.forward.keyframe_wanted());
            if numbered.is_empty() {
                continue;
            }
            let mut complete = false;
            for (out, from) in numbered {
                // Only a keyframe's first packet says that it is one.
                let keyframe = from.info.keyframe || keyframes.contains(&from.timestamp);
                let priority = match (keyframe, from.info.tid) {
                    (true, _) => Repair::Keyframe,
                    (false, 0) if kind == TrackKind::Screen => Repair::Screen,
                    (false, 0) => Repair::Base,
                    _ => Repair::Upper,
                };
                let mut payload = from.payload.clone();
                if codec == Codec::Vp8 {
                    rewrite_vp8(&mut payload, &from.info, out.picture_id, out.tl0);
                }
                let class = usize::from(kind != TrackKind::Screen);
                let camera_at_once = kind == TrackKind::Camera;
                let mut sent_as = pt;
                let covered = halves > 0 && from.info.tid == 0;
                if covered {
                    // RFC 2198 with only its last block: one byte naming what is inside.
                    payload.insert(0, *pt);
                    sent_as = protect::RED_PT.into();
                    listener
                        .protection
                        .queued(mid, out.seq, out.timestamp, payload.len() + 40);
                    complete |= from.marker;
                }
                listener.pacer.push(
                    class,
                    payload.len() + 40,
                    Queued {
                        source: source.clone(),
                        mid,
                        pt: sent_as,
                        seq: out.seq,
                        timestamp: out.timestamp,
                        marker: from.marker,
                        ext: ExtensionValues {
                            video_orientation: orientation,
                            // Show the camera as soon as it can be decoded. A browser otherwise
                            // times its frames by a fit of arrival against capture time, which
                            // one late burst pushes back for a long while.
                            play_delay_min: camera_at_once.then(|| MediaTime::from_hundredths(0)),
                            play_delay_max: camera_at_once.then(|| MediaTime::from_hundredths(10)),
                            ..ExtensionValues::default()
                        },
                        received_at,
                        priority,
                        payload,
                        covered,
                    },
                    now,
                );
            }
            let mut parity = complete
                .then(|| listener.protection.close(mid, halves))
                .flatten();
            if let Some(block) = &mut parity {
                // Parity is repair like any other: only as much as the budget has room for.
                let (bytes, budget) = (block.bytes, &mut listener.budget);
                // The estimate follows what arrives, so the link carries what is lost on top.
                let arrives = 1.0 - listener.bwe.loss().min(0.5);
                budget.set_link((listener.bwe.estimate_bps() as f32 / arrives) as u64);
                block
                    .rows
                    .retain(|_| budget.ask(Purpose::Parity, Repair::Base, bytes, now));
            }
            if let Some(block) = parity.filter(|block| !block.rows.is_empty())
                && let Some(first) = sub.forward.reserve(block.rows.len() as u64)
            {
                let template = Parity {
                    source: source.clone(),
                    mid,
                    pt: protect::RED_PT.into(),
                    timestamp: sub.forward.sent_timestamp(),
                    received_at,
                    class: usize::from(kind != TrackKind::Screen),
                };
                listener.protection.plan(mid, block, first, template);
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
        if let Some(publisher) = self.peers.get_mut(&*source.0) {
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
        // What starting on each quality of a screen takes.
        let mut starting: HashMap<Publication, Vec<(u8, u64)>> = HashMap::new();
        for (id, peer) in &mut self.peers {
            peer.meters.retain(|_, meter| meter.alive(now));
            let heavy_loss = peer.requests.heavy_loss(now);
            for &mid in peer.inbound.keys() {
                let mut options = Vec::new();
                let newest = (0..3)
                    .filter_map(|spatial| peer.meters.get(&(mid, spatial)))
                    .map(LayerMeter::last)
                    .max();
                let smallest = (0..3).find(|&spatial| peer.meters.contains_key(&(mid, spatial)));
                for spatial in 0..3 {
                    if let Some(meter) = peer.meters.get(&(mid, spatial))
                        && newest
                            .is_some_and(|newest| meter.flows(newest, Some(spatial) != smallest))
                        && (Some(spatial) == smallest || meter.measured(now))
                    {
                        if peer.inbound.get(&mid) == Some(&TrackKind::Screen) {
                            starting
                                .entry((id.as_str().into(), peer.generation, mid))
                                .or_default()
                                .push((spatial, meter.keyframe_bits()));
                        }
                        options.extend(
                            meter.costs(now).into_iter().map(|(temporal, bps)| {
                                (Layer { spatial, temporal }, bps * 21 / 20)
                            }),
                        );
                    }
                }
                // A large picture is many packets a frame: at heavy loss on the way up only
                // the smallest layer comes through whole often enough.
                if heavy_loss && let Some(smallest) = options.first().map(|o| o.0.spatial) {
                    options.retain(|o| o.0.spatial == smallest);
                }
                if !options.is_empty() {
                    let favoured = peer.spotlight || speaker.as_deref() == Some(id);
                    costs.insert(
                        (id.as_str().into(), peer.generation, mid),
                        (favoured, options),
                    );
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
                    // What cannot be rationed is left out of the plan.
                    .filter(|(_, mic)| mic.sending(now) && !mic.channel)
                    .map(move |(&mid, mic)| {
                        let spoken = !mic.levelled || talking.contains(id);
                        (
                            (id.as_str().into(), peer.generation, mid),
                            (spoken, mic.bps as u64),
                        )
                    })
            })
            .collect();
        let mut keyframes = Vec::new();
        // Publishers whose own uplink has a hole, once video of theirs is arriving again: the
        // first thing back is often only a check, and there is nothing to ask for yet.
        let holed: HashSet<u64> = self
            .peers
            .values_mut()
            .filter(|peer| peer.holed && costs.keys().any(|key| key.1 == peer.generation))
            .map(|peer| {
                peer.holed = false;
                peer.generation
            })
            .collect();
        for listener in self.peers.values_mut() {
            // Parity has rules of its own for a lossy link: there the camera layers follow them.
            let protected = self.video_parity && !listener.protection.mids.is_empty();
            let from = if protected {
                LOSSY_FROM
            } else {
                lossy_from(listener.metrics.rtt_ms.map(Duration::from_millis))
            };
            let bwe = &listener.bwe;
            listener.lossy = lossy(
                listener.lossy,
                bwe.measured_loss(),
                bwe.scattered_loss(),
                LOSSY_FROM,
                now,
            );
            listener.small_cameras = lossy(
                listener.small_cameras,
                bwe.measured_loss(),
                bwe.scattered_loss(),
                from,
                now,
            );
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
            let mut sources: Vec<Source<Publication>> = listener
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
            // What it would take to send everything at its best, with the headroom the plan keeps.
            let best: u64 = sources
                .iter()
                .filter_map(|s| s.options.iter().map(|o| o.1).max())
                .sum();
            listener.want_bps = best * 13 / 10 + heard.iter().map(|m| m.1).sum::<u64>() * 2;
            // Leave room for voice (with its copies) and for resending what gets lost.
            let video =
                (listener.bwe.estimate_bps() as f32 * 0.9 / (1.0 + listener.bwe.loss())) as u64;
            // Parity takes nothing from that budget: it is only sent where everything at its
            // best, and the parity on it, leaves room for it.
            // Emergency repair on a lossy link: the small pictures, well protected, are what
            // gets through.
            let emergency = listener.in_emergency();
            if emergency {
                for source in &mut sources {
                    let smallest = source.options[0].0.spatial;
                    source
                        .options
                        .retain(|(layer, _)| layer.spatial == smallest);
                }
            }
            let wanted = self.video_parity || emergency;
            let halves = match wanted && !listener.protection.mids.is_empty() {
                true => parity_for(&listener.bwe, emergency, now),
                false => 0,
            };
            if halves > 0 {
                let best = sources.iter().filter_map(|s| s.options.last()).map(|o| o.1);
                listener.room = fec::room(
                    listener.room,
                    best.sum::<u64>() * (2 + halves as u64) / 2,
                    listener.bwe.estimate_bps(),
                    listener.bwe.loss(),
                );
            }
            listener.halves = if listener.room { halves } else { 0 };
            // Parity is what keeps a large frame whole, so only without it is there a reason to
            // hold the large camera layers back: never both against one loss.
            if listener.small_cameras.is_some() && listener.halves == 0 {
                for source in &mut sources {
                    if listener.subscriptions[&source.key].kind == TrackKind::Camera {
                        let smallest = source.options[0].0.spatial;
                        source
                            .options
                            .retain(|(layer, _)| layer.spatial == smallest);
                    }
                }
            }
            let refresh = std::mem::take(&mut listener.refresh);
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
            // Talk stops for a few seconds all the time. A picture there was no room for beside it
            // is not to come back into such a pause and be in the way when it goes on.
            let held = heard.is_empty()
                && listener
                    .crowded_out
                    .is_some_and(|at| now.saturating_duration_since(at) < TRIAL_AFTER);
            let budget = match held {
                true => budget.saturating_sub(listener.voice_then),
                false => budget,
            };
            // A screen starts light and goes sharper from there, one keyframe at a time.
            // Not while something waits on the link already: it is fuller than it looks.
            let spare = match listener.bwe.flowing() {
                true => budget.saturating_sub(listener.camera_bps),
                false => 0,
            };
            for source in &mut sources {
                let Some(starting) = starting.get(&source.key) else {
                    continue;
                };
                let lightest = source.options[0].0.spatial;
                let on = listener.subscriptions[&source.key]
                    .forward
                    .current()
                    .unwrap_or(lightest);
                source.options.retain(|(layer, _)| {
                    layer.spatial <= on.max(lightest)
                        || starting.iter().any(|&(spatial, bits)| {
                            spatial == layer.spatial && bits <= spare * SWITCH_WITHIN
                        })
                });
            }
            let picks = listener.allocator.allocate(&sources, budget, now);
            if !heard.is_empty() {
                listener.crowded_out = picks.iter().all(|p| p.1.is_none()).then_some(now);
                listener.voice_then = voice;
            }
            listener.camera_bps = picks
                .iter()
                .filter_map(|(key, layer)| {
                    let source = sources.iter().find(|s| s.key == *key)?;
                    let option = source.options.iter().find(|o| Some(o.0) == *layer)?;
                    (source.priority != Priority::Share).then_some(option.1)
                })
                .sum();
            // With no voice and every picture paused nothing is sent at all, and the estimate has
            // nothing to grow on: after a while the cheapest one goes anyway.
            let silent = heard.is_empty() && listener.metrics.audio_out_bps == 0;
            let idle = silent && picks.iter().all(|p| p.1.is_none());
            if idle {
                listener.idle_since.get_or_insert(now);
                listener.busy_since = None;
            } else {
                let busy = *listener.busy_since.get_or_insert(now);
                if !silent || now.saturating_duration_since(busy) >= LASTED {
                    listener.idle_since = None;
                }
            }
            let waited = listener
                .idle_since
                .is_some_and(|at| now.saturating_duration_since(at) >= TRIAL_AFTER);
            let trial = sources
                .iter()
                .filter(|_| idle && waited && self.pause_cameras)
                .min_by_key(|s| s.options[0].1)
                .map(|s| (s.key.clone(), s.options[0].0));
            // A trial comes after a long silence, and what overfilled the link before that says
            // nothing about it now: kept, it holds the estimate to a crawl below what a picture
            // costs, and the picture is not taken up again.
            if trial.is_some() && !listener.tried {
                listener.bwe.forget_ceiling();
            }
            listener.tried = trial.is_some();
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
                // A paused screen may have a keyframe half sent. The rest of it is no use, and
                // would go into a link that has just turned out too small.
                if layer.is_none() && sub.kind == TrackKind::Screen {
                    listener.pacer.retain(0, |packet| packet.source != source);
                    listener.protection.clear(&HashSet::from([sub.mid]));
                }
                sub.forward.set_want(layer);
                if let Some(current) = sub
                    .forward
                    .current()
                    .filter(|_| refresh || holed.contains(&source.1))
                {
                    keyframes.push((source.clone(), current));
                }
                if let Some(wanted) = sub.forward.keyframe_wanted() {
                    keyframes.push((source, wanted));
                }
            }
        }
        for ((publisher, generation, mid), layer) in keyframes {
            if let Some(peer) = self
                .peers
                .get_mut(&*publisher)
                .filter(|p| p.generation == generation)
            {
                peer.request_keyframe(mid, layer, now);
            }
        }
        self.mark_unwatched();
    }

    /// Which published layers nobody takes or waits for.
    fn mark_unwatched(&mut self) {
        let watched: HashSet<(Publication, u8)> = self
            .peers
            .values()
            .flat_map(|peer| &peer.subscriptions)
            .flat_map(|(source, sub)| {
                [sub.forward.current(), sub.forward.keyframe_wanted()]
                    .into_iter()
                    .flatten()
                    .map(move |rank| (source.clone(), rank))
            })
            .collect();
        for (id, peer) in &mut self.peers {
            peer.unwatched = peer
                .video_streams
                .values()
                .filter(|&&(mid, rank)| {
                    !watched.contains(&((id.as_str().into(), peer.generation, mid), rank))
                })
                .copied()
                .collect();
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

/// Make the listener's jitter buffer forget: one packet of comfort noise, and after it the sound
/// the buffer held, which the change of codec that follows empties it of.
#[allow(clippy::too_many_arguments)]
fn send_again(
    listener: &mut Peer,
    source: &Publication,
    mid: Mid,
    opus: Pt,
    first: u64,
    live: u32,
    again: Vec<(u32, Vec<u8>)>,
    now: Instant,
) {
    let noise = again.first().map_or(live, |(timestamp, _)| *timestamp);
    // Its one byte is the level: the quietest there is.
    let noise = (Pt::from(CN_PT), noise.wrapping_sub(960), vec![127]);
    let again = again
        .into_iter()
        .map(|(timestamp, data)| (opus, timestamp, data));
    for (seq, (pt, timestamp, payload)) in (first..).zip(std::iter::once(noise).chain(again)) {
        listener.budget.media(true, payload.len(), now);
        listener.traffic.bytes[2] += payload.len() as u64;
        listener.traffic.voice_packets += 1;
        listener.write(
            Queued {
                source: source.clone(),
                mid,
                pt,
                seq,
                timestamp,
                marker: false,
                ext: ExtensionValues::default(),
                received_at: now,
                priority: Repair::Voice,
                payload,
                covered: false,
            },
            false,
            now,
        );
    }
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
    let wanted = listener.bwe.loss() > 0.02 && listener.listening.copies > 0;
    let link = listener.link_bps();
    let Some(sub) = listener.subscriptions.get_mut(source) else {
        return;
    };
    // The repeat is a copy like any other, and comes out of the same budget.
    listener.budget.set_link(link);
    listener.budget.media(true, packed.frame.data.len(), now);
    let copy = wanted
        && sub.bundle.last_len().is_some_and(|len| {
            listener
                .budget
                .ask(Purpose::Copy, Repair::Voice, len + 4, now)
        });
    let (seq, timestamp) = packed.number(&mut sub.forward, now);
    let repeated = sub.bundle.repeat(*opus_pt, seq, &packed.frame, copy);
    let (pt, payload) = match (red_pt, repeated) {
        (Some(red_pt), Some(payload)) => (red_pt, payload),
        _ => (opus_pt, packed.frame.data),
    };
    listener.traffic.bytes[2] += payload.len() as u64;
    listener.traffic.voice_packets += 1;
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
            priority: Repair::Voice,
            payload,
            covered: false,
        },
        false,
        now,
    );
}

#[cfg(test)]
mod lossy_tests {
    use super::*;

    /// Feed one loss reading every allocation round and count how often the verdict changes.
    fn switches(readings: impl IntoIterator<Item = Option<f32>>) -> (usize, bool) {
        let start = Instant::now();
        let (mut since, mut switches) = (None, 0);
        for (round, loss) in (0..).zip(readings) {
            let next = lossy(
                since,
                loss,
                loss.unwrap_or(0.0),
                LOSSY_FROM,
                start + ALLOCATE_EVERY * round,
            );
            switches += usize::from(next.is_some() != since.is_some());
            since = next;
        }
        (switches, since.is_some())
    }

    fn for_seconds(seconds: u32, loss: Option<f32>) -> impl Iterator<Item = Option<f32>> {
        std::iter::repeat_n(loss, (seconds * 5) as usize)
    }

    #[test]
    fn loss_that_comes_in_bouts_switches_once() {
        let bouts =
            (0..10).flat_map(|_| for_seconds(3, Some(0.2)).chain(for_seconds(3, Some(0.02))));
        assert_eq!(switches(bouts), (1, true));
    }

    #[test]
    fn a_new_path_with_nothing_measured_yet_changes_nothing() {
        let readings = for_seconds(3, Some(0.2))
            .chain(for_seconds(30, None))
            .chain(for_seconds(3, Some(0.2)));
        assert_eq!(switches(readings), (1, true));
    }

    #[test]
    fn a_single_gap_does_not_count() {
        let start = Instant::now();
        assert_eq!(lossy(None, Some(0.27), 0.0, LOSSY_FROM, start), None);
    }

    #[test]
    fn a_short_round_trip_makes_more_loss_good() {
        let at = |ms| lossy_from(Some(Duration::from_millis(ms)));
        assert_eq!(lossy_from(None), MOST_MADE_GOOD);
        assert_eq!(at(600), LOSSY_FROM);
        assert_eq!(at(300), LOSSY_FROM);
        assert!(at(150) > 0.2 && at(150) < 0.25);
        assert_eq!(at(40), MOST_MADE_GOOD);
    }

    #[test]
    fn a_link_that_stays_clean_is_released() {
        let readings = for_seconds(3, Some(0.2)).chain(for_seconds(20, Some(0.0)));
        assert_eq!(switches(readings), (2, false));
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread's rooms have copied a keyframe out whole.
    pub(crate) static WHOLE_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The number of this keyframe's first packet, if all of the keyframe is here.
fn keyframe_start(recent: &VecDeque<Recent>, timestamp: u32) -> Option<u64> {
    let first = recent
        .iter()
        .filter(|r| r.timestamp == timestamp && r.info.keyframe)
        .map(|r| r.seq)
        .min()?;
    let last = recent
        .iter()
        .find(|r| r.timestamp == timestamp && r.marker)
        .map(|r| r.seq)?;
    let len = usize::try_from((last + 1).saturating_sub(first)).ok()?;
    if len > recent.len() {
        return None;
    }
    // Some may have come twice.
    let mut here = vec![false; len];
    for r in recent.iter().filter(|r| (first..=last).contains(&r.seq)) {
        here[(r.seq - first) as usize] = true;
    }
    here.iter().all(|&h| h).then_some(first)
}

/// Everything from the first packet of this keyframe on, in order, if all of the keyframe is here.
fn whole_keyframe(recent: &VecDeque<Recent>, timestamp: u32) -> Vec<Recent> {
    #[cfg(test)]
    WHOLE_BUILT.set(WHOLE_BUILT.get() + 1);
    let Some(first) = keyframe_start(recent, timestamp) else {
        return Vec::new();
    };
    let mut packets: Vec<Recent> = recent.iter().filter(|r| r.seq >= first).cloned().collect();
    packets.sort_by_key(|r| r.seq);
    packets.dedup_by_key(|r| r.seq);
    packets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_kept_for_people_who_left() {
        let now = Instant::now();
        let mut room = Room::new("192.0.2.1:4000".parse().unwrap(), None, true);
        for n in 0..100 {
            let id = format!("p{n}");
            room.add_peer(&id, Permissions::all(), false, now).unwrap();
            room.speakers.observe(&id, 10, true, now);
            room.remove_peer(&id);
            // A change that was on its way when they left.
            room.set_permissions(&id, Permissions::default());
        }
        assert!(room.peers.is_empty() && room.permissions.is_empty());
        assert!(room.speakers.current(now).is_empty());
    }
    /// A report claiming one packet, in a two-bit vector whose first status is the reserved one.
    #[test]
    fn a_report_the_stack_cannot_read_is_dropped() {
        let mut report = Twcc {
            sender_ssrc: 1.into(),
            ssrc: 2.into(),
            base_seq: 0,
            status_count: 1,
            reference_time: 0,
            feedback_count: 0,
            chunks: Default::default(),
            delta: Default::default(),
        };
        let chunk: &[u8] = &[0xF0, 0x00];
        report.chunks.push_back(chunk.try_into().unwrap());
        assert_eq!(reported(report, 0, Instant::now()), None);
    }

    #[test]
    fn feedback_beyond_what_a_browser_sends_is_not_read() {
        let mut budget = STATUSES_PER_POLL;
        assert!(!afford(&mut budget, u16::MAX));
        // The largest report a browser makes.
        assert!(afford(&mut budget, 1 << 15));
        assert!(!afford(&mut budget, 1));
        let mut budget = STATUSES_PER_POLL;
        assert_eq!((0..100).filter(|_| afford(&mut budget, 1)).count(), 32);
    }

    #[test]
    fn repeated_and_endless_requests_are_cut_to_the_newest() {
        let mid = Mid::from("a");
        let burst: Vec<(Mid, u16)> = (0..100).map(|seq| (mid, seq)).collect();
        // A burst asked for over and over is all there, once.
        assert_eq!(worth_repairing(burst.repeat(50)), burst);
        let flood = (0..5_000).map(|seq| (mid, seq)).collect();
        let kept = worth_repairing(flood);
        assert_eq!(kept.len(), REPAIRS_PER_POLL);
        assert_eq!(kept.last(), Some(&(mid, 4_999)));
    }

    #[test]
    fn a_rejected_check_leaves_the_username_as_it_was() {
        let now = Instant::now();
        let mut rtc = str0m::Rtc::builder().set_rtp_mode(true).build(now);
        let addr = "198.51.100.1:5000".parse().unwrap();
        rtc.add_local_candidate(str0m::Candidate::host(addr, Protocol::Udp).unwrap());
        let mut api = rtc.sdp_api();
        api.add_media(
            str0m::media::MediaKind::Audio,
            str0m::media::Direction::SendOnly,
            None,
            None,
            None,
        );
        let offer = api.apply().unwrap().0.to_sdp_string();
        let server = "192.0.2.1:4000".parse().unwrap();
        let mut room = Room::new(server, None, true);
        room.add_peer("a", Permissions::all(), false, now).unwrap();
        room.accept_offer("a", &offer).unwrap();
        let before = room.peers["a"].remote_ufrag().unwrap().to_string();

        // Readable enough to name another user, but not a message the stack accepts: it has
        // neither priority nor signature.
        let mut check = vec![0, 1, 0, 12];
        check.extend(0x2112_A442u32.to_be_bytes());
        check.extend([7; 12]);
        check.extend([0, 6, 0, 8]);
        check.extend(b"serv:new");
        let mut out = Out::default();
        let result = room.receive("a", Protocol::Udp, addr, server, &check, now, &mut out);
        assert!(result.is_err());
        assert_eq!(room.peers["a"].remote_ufrag(), Some(before.as_str()));
    }
}
