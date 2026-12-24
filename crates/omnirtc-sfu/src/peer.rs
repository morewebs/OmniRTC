//! One participant's WebRTC connection: negotiation, what it publishes, and what is queued for it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use omnirtc_core::allocator::Allocator;
use omnirtc_core::bwe::BandwidthController;
use omnirtc_core::pacer::Pacer;
use omnirtc_core::path::PathTracker;
use omnirtc_core::red::History;
use omnirtc_core::request::Requests;
use omnirtc_core::video::VideoInfo;
use std::sync::OnceLock;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::crypto::dtls::DtlsCert;
use str0m::format::Codec;
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid, Pt, Rid};
use str0m::net::Protocol;
use str0m::rtp::{ExtensionValues, SeqNo};
use str0m::{Candidate, IceCreds, Rtc};

use crate::forward::Forward;
use crate::meter::LayerMeter;
use crate::{Error, Event, Result, Track, TrackKind};

/// Payload type offered for redundant audio; browsers accept their own numbering back.
pub(crate) const RED_PT: u8 = 63;
const STATS_INTERVAL: Duration = Duration::from_secs(2);
/// An unanswered subscription offer is sent again.
const OFFER_RETRY: Duration = Duration::from_secs(10);
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);

/// Latest connection measurements of one peer. `None` means not measured yet.
#[derive(Debug, Clone, Default)]
pub struct PeerMetrics {
    /// `new`, `checking`, `connected`, `completed` or `disconnected`.
    pub ice_state: &'static str,
    /// `udp` or `tcp`.
    pub protocol: &'static str,
    pub inbound_bps: Option<u64>,
    pub outbound_bps: Option<u64>,
    pub audio_in_bps: u64,
    pub video_in_bps: u64,
    pub audio_out_bps: u64,
    pub video_out_bps: u64,
    /// Worst recent packet loss in either direction, 0 to 1.
    pub loss: Option<f32>,
    pub rtt_ms: Option<u64>,
    /// What this peer's downlink is believed to carry.
    pub downlink_estimate_bps: u64,
}

/// A publication: (publisher, publisher's generation, its mid).
pub(crate) type Publication = (String, u64, Mid);

pub(crate) struct Subscription {
    pub mid: Mid,
    pub kind: TrackKind,
    pub forward: Forward,
}

struct PendingOffer {
    offer: SdpPendingOffer,
    sdp: String,
    tracks: Vec<(Publication, Mid, TrackKind)>,
    sent_at: Instant,
}

/// A packet waiting for its turn on a subscriber's link.
pub(crate) struct Queued {
    pub source: Publication,
    pub mid: Mid,
    pub pt: Pt,
    pub seq: u64,
    pub timestamp: u32,
    pub marker: bool,
    pub ext: ExtensionValues,
    pub received_at: Instant,
    pub payload: Vec<u8>,
}

pub(crate) struct Path {
    pub protocol: Protocol,
    pub addr: SocketAddr,
}

/// Bytes moved since the last report: audio in, video in, audio out, video out.
#[derive(Default)]
pub(crate) struct Traffic {
    pub bytes: [u64; 4],
    since: Option<Instant>,
}

/// A video packet as it arrived, kept briefly.
#[derive(Clone)]
pub(crate) struct Recent {
    pub seq: u64,
    pub timestamp: u32,
    pub marker: bool,
    pub info: VideoInfo,
    pub payload: Vec<u8>,
}

/// Enough for one large keyframe.
pub(crate) const RECENT: usize = 128;

pub(crate) struct Peer {
    pub generation: u64,
    pub spotlight: bool,
    pub rtc: Rtc,
    remote_creds: Option<IceCreds>,
    /// The username fragment of the first offer: which connection of this participant this is.
    pub first_ufrag: Option<String>,
    pub offer_accepted: bool,
    pub ready: bool,
    pub connected: bool,
    /// Tracks this peer publishes.
    pub inbound: HashMap<Mid, TrackKind>,
    /// Video mids the peer says carry its screen, possibly before they are negotiated.
    screen_mids: HashSet<Mid>,
    /// Those that have sent something; only these are offered to others.
    pub screens_live: HashSet<Mid>,
    /// Where this peer takes redundant audio.
    pub red_mids: HashSet<Mid>,
    pub meters: HashMap<(Mid, u8), LayerMeter>,
    /// Which rid carries each layer, for keyframe requests.
    pub rids: HashMap<(Mid, u8), Option<Rid>>,
    pub audio: HashMap<Mid, History>,
    pub recent: HashMap<(Mid, u8), VecDeque<Recent>>,
    /// Username fragments the client has checked with.
    pub ufrags: VecDeque<String>,
    keyframe_asked: HashMap<(Mid, u8), Instant>,
    /// When to ask for what of its video was lost on the way here.
    pub requests: Requests,
    /// Incoming video streams, by their SSRC.
    pub video_streams: HashMap<u32, (Mid, u8)>,
    /// Layers no subscriber takes: not worth asking for again.
    pub unwatched: HashSet<(Mid, u8)>,
    pub blocked_notice: HashMap<TrackKind, Instant>,
    pub seen: HashSet<(TrackKind, &'static str)>,
    pub subscriptions: HashMap<Publication, Subscription>,
    pending: Option<PendingOffer>,
    cache_set: HashSet<Mid>,
    pub bwe: BandwidthController,
    pub pacer: Pacer<Queued>,
    pub allocator: Allocator<Publication>,
    pub path: PathTracker<(u8, SocketAddr)>,
    /// When anything last arrived over the path in use.
    pub path_heard: Instant,
    pub last_sent: Instant,
    pub highest_twcc: u64,
    pub next_timeout: Instant,
    pub traffic: Traffic,
    pub metrics: PeerMetrics,
    last_totals: Option<(Instant, u64, u64)>,
    /// Every RTP packet sent and received, in the clear, for the proving ground to count.
    #[cfg(test)]
    pub tap: Vec<crate::proving::Tapped>,
}

pub(crate) fn protocol_code(protocol: Protocol) -> u8 {
    u8::from(protocol != Protocol::Udp)
}

fn ice_creds(sdp: &str) -> Option<IceCreds> {
    let value = |key: &str| {
        sdp.lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::to_string)
    };
    Some(IceCreds {
        ufrag: value("a=ice-ufrag:")?,
        pass: value("a=ice-pwd:")?,
    })
}

// str0m drops codecs it has no name for when it reads a description, so redundant audio (RFC
// 2198) is added to the descriptions we send and looked up in the ones we receive. The packets
// themselves it carries as an unknown codec.

/// Offer (or accept) redundant audio in every audio section that has Opus.
pub(crate) fn add_red(sdp: &str) -> String {
    let mut lines: Vec<String> = sdp.lines().map(str::to_string).collect();
    let mut start = 0;
    while start < lines.len() {
        let end = (start + 1..lines.len())
            .find(|&i| lines[i].starts_with("m="))
            .unwrap_or(lines.len());
        let opus = lines[start..end].iter().find_map(|line| {
            let (pt, codec) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
            codec.starts_with("opus/").then(|| pt.to_string())
        });
        let fields: Vec<&str> = lines[start].split(' ').collect();
        let red = RED_PT.to_string();
        if lines[start].starts_with("m=audio")
            && let Some(opus) = opus
            && !fields.iter().skip(3).any(|field| *field == red)
        {
            // First in the list: the codec the other side should send.
            let media = [&fields[..3], &[red.as_str()], &fields[3..]]
                .concat()
                .join(" ");
            lines[start] = media;
            lines.insert(end, format!("a=rtpmap:{red} red/48000/2"));
            lines.insert(end + 1, format!("a=fmtp:{red} {opus}/{opus}"));
            start = end + 2;
        } else {
            start = end;
        }
    }
    lines.iter().map(|line| format!("{line}\r\n")).collect()
}

/// The mids of the sections that name redundant audio.
fn red_mids(sdp: &str) -> HashSet<Mid> {
    let red = format!("a=rtpmap:{RED_PT} red/48000");
    let mut found = HashSet::new();
    for section in sdp.split("\nm=").skip(1) {
        if section.lines().any(|line| line.starts_with(&red))
            && let Some(mid) = section.lines().find_map(|line| line.strip_prefix("a=mid:"))
        {
            found.insert(Mid::from(mid.trim()));
        }
    }
    found
}

/// One certificate for the whole process: making one takes far longer than a room may be held up.
pub fn certificate() -> Option<DtlsCert> {
    static CERTIFICATE: OnceLock<Option<DtlsCert>> = OnceLock::new();
    CERTIFICATE
        .get_or_init(|| {
            str0m::crypto::from_feature_flags()
                .dtls_provider
                .generate_certificate()
        })
        .clone()
}

impl Peer {
    pub fn new(
        generation: u64,
        spotlight: bool,
        udp: SocketAddr,
        tcp: Option<SocketAddr>,
        now: Instant,
    ) -> Result<Self> {
        let mut config = Rtc::builder()
            .set_rtp_mode(true)
            .set_ice_lite(true)
            // Per-packet send and feedback records, for our own bandwidth control.
            .enable_raw_packets(true)
            .set_send_buffer_video(1_024)
            .set_stats_interval(Some(STATS_INTERVAL));
        if let Some(certificate) = certificate() {
            config = config.set_dtls_cert(certificate);
        }
        config.codec_config().add_config(
            RED_PT.into(),
            None,
            Codec::Unknown,
            str0m::media::Frequency::FORTY_EIGHT_KHZ,
            Some(2),
            Default::default(),
        );
        let mut rtc = config.build(now);
        let candidate = |addr, protocol| {
            Candidate::host(addr, protocol)
                .map_err(|e| Error::Media(format!("invalid candidate: {e}")))
        };
        rtc.add_local_candidate(candidate(udp, Protocol::Udp)?);
        if let Some(tcp) = tcp {
            rtc.add_local_candidate(candidate(tcp, Protocol::Tcp)?);
        }
        Ok(Peer {
            generation,
            spotlight,
            rtc,
            remote_creds: None,
            first_ufrag: None,
            offer_accepted: false,
            ready: false,
            connected: false,
            inbound: HashMap::new(),
            screen_mids: HashSet::new(),
            screens_live: HashSet::new(),
            red_mids: HashSet::new(),
            meters: HashMap::new(),
            rids: HashMap::new(),
            audio: HashMap::new(),
            recent: HashMap::new(),
            ufrags: VecDeque::new(),
            keyframe_asked: HashMap::new(),
            requests: Requests::default(),
            video_streams: HashMap::new(),
            unwatched: HashSet::new(),
            blocked_notice: HashMap::new(),
            seen: HashSet::new(),
            subscriptions: HashMap::new(),
            pending: None,
            cache_set: HashSet::new(),
            bwe: BandwidthController::new(now),
            pacer: Pacer::default(),
            allocator: Allocator::default(),
            path: PathTracker::default(),
            path_heard: now,
            last_sent: now,
            highest_twcc: 0,
            next_timeout: now,
            traffic: Traffic::default(),
            metrics: PeerMetrics {
                ice_state: "new",
                ..Default::default()
            },
            last_totals: None,
            #[cfg(test)]
            tap: Vec::new(),
        })
    }

    pub fn local_ufrag(&mut self) -> String {
        self.rtc.direct_api().local_ice_credentials().ufrag
    }

    pub fn remote_ufrag(&self) -> Option<&str> {
        self.remote_creds.as_ref().map(|c| c.ufrag.as_str())
    }

    /// Accept the peer's new username fragment, keeping the password we have. Returns the old
    /// one so a check that fails to verify can be undone.
    pub fn set_remote_ufrag(&mut self, ufrag: &str) -> Option<String> {
        let creds = self.remote_creds.as_mut()?;
        let old = std::mem::replace(&mut creds.ufrag, ufrag.to_string());
        let creds = creds.clone();
        self.rtc.direct_api().set_remote_ice_credentials(creds);
        Some(old)
    }

    /// Credentials named in a description are the current ones: our ICE-lite side never needs
    /// restarting, so tell str0m before it compares them.
    fn adopt_creds(&mut self, sdp: &str) {
        let Some(creds) = ice_creds(sdp) else { return };
        if self.remote_creds.is_some() {
            self.rtc
                .direct_api()
                .set_remote_ice_credentials(creds.clone());
        }
        self.remote_creds = Some(creds);
    }

    pub fn accept_offer(&mut self, sdp: &str) -> Result<String> {
        if self.pending.is_some() {
            return Err(Error::Media(
                "answer the pending offer before starting another negotiation".into(),
            ));
        }
        let offer = SdpOffer::from_sdp_string(sdp)
            .map_err(|e| Error::Media(format!("invalid SDP offer: {e}")))?;
        self.adopt_creds(sdp);
        let answer: SdpAnswer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| Error::Media(format!("failed to accept SDP offer: {e}")))?;
        self.offer_accepted = true;
        if self.first_ufrag.is_none() {
            self.first_ufrag = self.remote_ufrag().map(str::to_string);
        }
        let answer = answer.to_sdp_string();
        // Only if the peer offered it under the number we use.
        Ok(if red_mids(sdp).is_empty() {
            answer
        } else {
            add_red(&answer)
        })
    }

    pub fn add_remote_candidate(&mut self, candidate: &str) -> Result<()> {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            let candidate = Candidate::from_sdp_string(trimmed)
                .map_err(|e| Error::Media(format!("invalid ICE candidate: {e}")))?;
            self.rtc.add_remote_candidate(candidate);
        }
        Ok(())
    }

    pub fn mark_screen(&mut self, mid: &str) -> bool {
        let mid = Mid::from(mid);
        self.screen_mids.insert(mid);
        match self.inbound.get_mut(&mid) {
            Some(kind) if *kind == TrackKind::Camera => {
                *kind = TrackKind::Screen;
                true
            }
            _ => false,
        }
    }

    /// Start taking media on a negotiated mid.
    pub fn publishes(&mut self, mid: Mid, video: bool) {
        let kind = match video {
            false => TrackKind::Audio,
            true if self.screen_mids.contains(&mid) => TrackKind::Screen,
            true => TrackKind::Camera,
        };
        self.inbound.entry(mid).or_insert(kind);
    }

    /// Offer what changed in what there is to receive.
    pub fn offer(
        &mut self,
        id: &str,
        publications: &HashMap<Publication, TrackKind>,
        now: Instant,
    ) -> Option<Event> {
        if !self.ready || self.pending.is_some() {
            return None;
        }
        let mut api = self.rtc.sdp_api();
        let mut tracks = Vec::new();
        for (source, subscription) in &mut self.subscriptions {
            match publications.get(source) {
                Some(kind) => {
                    subscription.kind = *kind;
                    tracks.push((source.clone(), subscription.mid, *kind));
                }
                None => api.set_direction(subscription.mid, Direction::Inactive),
            }
        }
        for (source, kind) in publications {
            if source.0 == id || self.subscriptions.contains_key(source) {
                continue;
            }
            let media = if *kind == TrackKind::Audio {
                MediaKind::Audio
            } else {
                MediaKind::Video
            };
            let mid = api.add_media(
                media,
                Direction::SendOnly,
                Some(source.0.clone()),
                None,
                None,
            );
            tracks.push((source.clone(), mid, *kind));
        }
        let (offer, pending) = api.apply()?;
        let sdp = add_red(&offer.to_sdp_string());
        self.pending = Some(PendingOffer {
            offer: pending,
            sdp: sdp.clone(),
            tracks: tracks.clone(),
            sent_at: now,
        });
        Some(Self::offer_event(id, sdp, &tracks))
    }

    fn offer_event(id: &str, sdp: String, tracks: &[(Publication, Mid, TrackKind)]) -> Event {
        let tracks = tracks
            .iter()
            .map(|(source, mid, kind)| Track {
                peer: source.0.clone(),
                mid: mid.to_string(),
                kind: *kind,
            })
            .collect();
        Event::SubscriptionOffer {
            peer: id.to_string(),
            sdp,
            tracks,
        }
    }

    /// The unanswered offer again: always if `now` is `None`, else once it is old.
    pub fn resend_offer(&mut self, id: &str, now: Option<Instant>) -> Option<Event> {
        let pending = self.pending.as_mut()?;
        if let Some(now) = now {
            if now.saturating_duration_since(pending.sent_at) < OFFER_RETRY {
                return None;
            }
            pending.sent_at = now;
        }
        Some(Self::offer_event(id, pending.sdp.clone(), &pending.tracks))
    }

    /// Returns the publications this peer started receiving.
    pub fn accept_answer(&mut self, sdp: &str) -> Result<Vec<Publication>> {
        let answer = SdpAnswer::from_sdp_string(sdp)
            .map_err(|e| Error::Media(format!("invalid SDP answer: {e}")))?;
        let Some(pending) = self.pending.take() else {
            // An answer to an offer that was sent twice.
            return Ok(Vec::new());
        };
        self.adopt_creds(sdp);
        self.red_mids = red_mids(sdp);
        if let Err(error) = self.rtc.sdp_api().accept_answer(pending.offer, answer) {
            self.ready = false;
            return Err(Error::Media(format!("SDP answer was rejected: {error}")));
        }
        let mut old = std::mem::take(&mut self.subscriptions);
        let mut added = Vec::new();
        for (source, mid, kind) in pending.tracks {
            let subscription = old.remove(&source).unwrap_or_else(|| {
                added.push(source.clone());
                Subscription {
                    mid,
                    kind,
                    forward: Forward::default(),
                }
            });
            self.subscriptions.insert(source, subscription);
        }
        Ok(added)
    }

    /// Ask the publisher of `mid` for a keyframe on one layer, at most twice a second.
    pub fn request_keyframe(&mut self, mid: Mid, rank: u8, now: Instant) {
        if self
            .inbound
            .get(&mid)
            .is_none_or(|kind| *kind == TrackKind::Audio)
            || self
                .keyframe_asked
                .get(&(mid, rank))
                .is_some_and(|at| now.saturating_duration_since(*at) < KEYFRAME_INTERVAL)
        {
            return;
        }
        let rid = self.rids.get(&(mid, rank)).copied().flatten();
        if let Some(stream) = self.rtc.direct_api().stream_rx_by_mid(mid, rid) {
            stream.request_keyframe(KeyframeRequestKind::Pli);
            self.keyframe_asked.insert((mid, rank), now);
            self.next_timeout = now;
        }
    }

    /// A packet came on this video stream, which replaces any other that carried the layer.
    pub fn watch_stream(&mut self, ssrc: u32, mid: Mid, rank: u8) {
        if self.video_streams.contains_key(&ssrc) {
            return;
        }
        let requests = &mut self.requests;
        self.video_streams.retain(|&old, layer| {
            let replaced = *layer == (mid, rank);
            if replaced {
                requests.forget(old);
            }
            !replaced
        });
        self.video_streams.insert(ssrc, (mid, rank));
    }

    /// str0m would ask for every gap at once, every 33 ms, five times over. Its requests are
    /// kept off every video stream and let through only when one is worth making. One left on,
    /// even with nothing to send (a screen nobody shares), keeps str0m's request timer running,
    /// and a request let through then finds that it has just run and is never sent.
    fn keep_quiet(&mut self) {
        let mut api = self.rtc.direct_api();
        for (&mid, _) in self.inbound.iter().filter(|(_, k)| **k != TrackKind::Audio) {
            let layers = self.rids.iter().filter(|((of, _), _)| *of == mid);
            for rid in std::iter::once(None).chain(layers.map(|(_, rid)| *rid)) {
                if let Some(stream) = api.stream_rx_by_mid(mid, rid) {
                    stream.suppress_nack(true);
                }
            }
        }
    }

    fn let_ask(&mut self, mid: Mid, rank: u8) {
        let rid = self.rids.get(&(mid, rank)).copied().flatten();
        if let Some(stream) = self.rtc.direct_api().stream_rx_by_mid(mid, rid) {
            stream.suppress_nack(false);
        }
    }

    /// Let str0m ask for the streams that are due. Returns whether there is anything to send.
    pub fn ask_for_resends(&mut self, now: Instant) -> bool {
        self.keep_quiet();
        let round_trip = self.metrics.rtt_ms.map(Duration::from_millis);
        let (streams, unwatched) = (&self.video_streams, &self.unwatched);
        let due: Vec<(Mid, u8)> = self
            .requests
            .due(
                |ssrc| streams.get(&ssrc).is_some_and(|s| !unwatched.contains(s)),
                round_trip,
                now,
            )
            .into_iter()
            .filter_map(|ssrc| self.video_streams.get(&ssrc).copied())
            .collect();
        if due.is_empty() {
            return false;
        }
        for &(mid, rank) in &due {
            self.let_ask(mid, rank);
        }
        // Its timers are what make the request.
        let asked = self.rtc.handle_input(str0m::Input::Timeout(now)).is_ok();
        self.keep_quiet();
        asked
    }

    /// Hand one packet to str0m, which adds the header extensions and encrypts.
    pub fn write(&mut self, packet: Queued, nackable: bool) {
        let mut api = self.rtc.direct_api();
        let Some(stream) = api.stream_tx_by_mid(packet.mid, None) else {
            return;
        };
        if nackable && self.cache_set.insert(packet.mid) {
            // Keep three seconds for resends, and do not stop answering when many are asked for:
            // on a lossy link that is exactly when they are needed.
            stream.set_rtx_cache(1_024, Duration::from_secs(3), None);
        }
        let _ = stream.write_rtp(
            packet.pt,
            SeqNo::from(packet.seq),
            packet.timestamp,
            packet.received_at,
            packet.marker,
            packet.ext,
            nackable,
            packet.payload,
        );
    }

    pub fn totals(&mut self, at: Instant, received: u64, sent: u64) {
        if let Some((before, received_before, sent_before)) = self.last_totals {
            let seconds = at.saturating_duration_since(before).as_secs_f64();
            if seconds > 0.0 {
                let rate =
                    |now: u64, then: u64| (now.saturating_sub(then) as f64 * 8.0 / seconds) as u64;
                self.metrics.inbound_bps = Some(rate(received, received_before));
                self.metrics.outbound_bps = Some(rate(sent, sent_before));
            }
        }
        self.last_totals = Some((at, received, sent));
        if let Some(since) = self.traffic.since {
            let seconds = at.saturating_duration_since(since).as_secs_f64().max(0.1);
            let [ai, vi, ao, vo] = self
                .traffic
                .bytes
                .map(|bytes| (bytes as f64 * 8.0 / seconds) as u64);
            (self.metrics.audio_in_bps, self.metrics.video_in_bps) = (ai, vi);
            (self.metrics.audio_out_bps, self.metrics.video_out_bps) = (ao, vo);
        }
        self.traffic = Traffic {
            bytes: [0; 4],
            since: Some(at),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redundant_audio_is_added_to_audio_sections_only() {
        let sdp = "v=0\r\nm=audio 9 X 111\r\na=mid:a\r\na=rtpmap:111 opus/48000/2\r\nm=video 9 X 96\r\na=mid:v\r\na=rtpmap:96 VP8/90000\r\n";
        let added = add_red(sdp);
        assert!(added.contains("m=audio 9 X 63 111\r\n"), "{added}");
        assert!(
            added.contains("a=rtpmap:63 red/48000/2\r\na=fmtp:63 111/111\r\nm=video 9 X 96\r\n"),
            "{added}"
        );
        assert_eq!(add_red(&added), added);
        assert_eq!(red_mids(&added), HashSet::from([Mid::from("a")]));
    }
}
