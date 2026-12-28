//! One participant's WebRTC connection: negotiation, what it publishes, and what is queued for it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use omnirtc_core::allocator::Allocator;
use omnirtc_core::bwe::BandwidthController;
use omnirtc_core::pacer::Pacer;
use omnirtc_core::path::PathTracker;
use omnirtc_core::ration::HEADERS_BPS;
use omnirtc_core::repair::{Priority, RepairBudget, Resends, Verdict};
use omnirtc_core::request::Requests;
use omnirtc_core::video::VideoInfo;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::crypto::dtls::DtlsCert;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid, Pt, Rid};
use str0m::net::Protocol;
use str0m::rtp::{Extension, ExtensionValues, RtpHeader, SeqNo, Ssrc, VideoOrientation};
use str0m::{Candidate, IceCreds, Rtc};

use crate::forward::Forward;
use crate::meter::LayerMeter;
use crate::order::Order;
use crate::protect::{self, Protection};
use crate::rewind::{CN_PT, Rewind, add_cn};
use crate::screen;
use crate::voices::{Bundle, Listening, Microphone};
use crate::{Error, Event, Result, Track, TrackKind};

/// Payload type offered for redundant audio; browsers accept their own numbering back.
pub(crate) const RED_PT: u8 = 63;
const STATS_INTERVAL: Duration = Duration::from_secs(2);
/// An unanswered subscription offer is sent again.
const OFFER_RETRY: Duration = Duration::from_secs(10);
const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);
/// A screen's keyframe is large and takes over a second to cross a narrow uplink. Listeners ask
/// again all that time, and a publisher asked again makes another: the link then carries nothing
/// but keyframes that do not complete. Once one is here, the camera's interval is enough.
const SCREEN_KEYFRAME_INTERVAL: Duration = Duration::from_secs(3);
/// A screen keyframe of which nothing has come for this long is not coming any more. Until then
/// it is on its way, and one asked for meanwhile only queues behind it: on an uplink that takes
/// seconds to carry one, the queue then never empties, and the voice waits in it.
const KEYFRAME_STALLED: Duration = Duration::from_secs(1);
/// Tracks taken from one peer. A browser uses three; without a limit one offer could add
/// hundreds to every other person's connection.
pub(crate) const MAX_PUBLICATIONS: usize = 16;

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
    /// Repair sent to this peer since it joined: resends it asked for, and redundant voice.
    pub resent_bytes: u64,
    pub copy_bytes: u64,
    pub parity_bytes: u64,
    /// Repair refused because the cap or the link was full. Emergency repair raises the cap,
    /// not what the link carries.
    pub capped_bytes: u64,
    /// Repair as a percent of the media sent to this peer over the last two seconds.
    pub repair_percent: f32,
    /// Emergency repair is on for this peer's room.
    pub emergency_repair: bool,
}

/// Loss up to which a gap on a reordering link is taken for a late packet first.
const QUIET_LOSS: f32 = 0.005;
/// A publication: (publisher, publisher's generation, its mid). Copied onto every queued packet,
/// so the name is shared.
pub(crate) type Publication = (Arc<str>, u64, Mid);

pub(crate) struct Subscription {
    pub mid: Mid,
    pub kind: TrackKind,
    pub forward: Forward,
    /// Audio waiting to share a packet.
    pub bundle: Bundle,
    /// Making the listener's buffer forget a queue (see `rewind`).
    pub rewind: Rewind,
}

struct PendingOffer {
    /// `None` for a description sent again with nothing changed but what is said about codecs.
    offer: Option<SdpPendingOffer>,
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
    pub priority: Priority,
    pub payload: Vec<u8>,
    /// Parity covers it, so it is not resent the usual way (see `protect`).
    pub covered: bool,
}

/// What a block's parity packets have in common with the frame they protect.
pub(crate) struct Parity {
    pub source: Publication,
    pub mid: Mid,
    pub pt: Pt,
    pub timestamp: u32,
    pub received_at: Instant,
    pub class: usize,
}

pub(crate) struct Path {
    pub protocol: Protocol,
    pub addr: SocketAddr,
}

/// Bytes moved since the last report: audio in, video in, audio out, video out.
#[derive(Default)]
pub(crate) struct Traffic {
    pub bytes: [u64; 4],
    /// Voice packets sent: their headers are most of what quiet voice takes of a link.
    pub voice_packets: u64,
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

/// A camera or screen packet on its way to the listeners.
pub(crate) struct Pending {
    pub kind: TrackKind,
    pub params: PayloadParams,
    pub layer: u8,
    pub arrived: Recent,
    pub orientation: Option<VideoOrientation>,
    pub received_at: Instant,
}

/// Enough for one large keyframe.
pub(crate) const RECENT: usize = 128;
/// A screen's can be larger: a slide that is a photograph. Kept from its first packet on.
pub(crate) const RECENT_SCREEN: usize = 1_024;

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
    /// The codecs it offered to send on each mid.
    pub offered: HashMap<Mid, Arc<HashSet<String>>>,
    /// Those of each publication this peer may be offered.
    pub source_codecs: HashMap<Publication, Arc<HashSet<String>>>,
    /// Those that have sent something; only these are offered to others.
    pub screens_live: HashSet<Mid>,
    /// Where this peer takes redundant audio.
    pub red_mids: HashSet<Mid>,
    /// The sections whose listener takes comfort noise.
    pub cn_mids: HashSet<Mid>,
    /// Whether this peer runs the browser voice channel, once its own voice has shown it.
    pub voice_channel: Option<bool>,
    /// Its last answer said that it plays voice without the channel.
    pub plain_voice: bool,
    pub meters: HashMap<(Mid, u8), LayerMeter>,
    /// Which rid carries each layer, for keyframe requests.
    pub rids: HashMap<(Mid, u8), Option<Rid>>,
    pub audio: HashMap<Mid, Microphone>,
    /// How the voices of others are fitted into this peer's downlink.
    pub listening: Listening,
    pub recent: HashMap<(Mid, u8), VecDeque<Recent>>,
    /// Camera packets waiting for an earlier one, by stream.
    pub order: HashMap<(Mid, u32), Order<Pending>>,
    /// Username fragments the client has checked with.
    pub ufrags: VecDeque<String>,
    keyframe_asked: HashMap<(Mid, u8), Instant>,
    /// When the end of the last keyframe arrived.
    pub keyframe_came: HashMap<(Mid, u8), Instant>,
    /// When a packet last came of a screen keyframe that is not whole yet.
    pub keyframe_coming: HashMap<(Mid, u8), Instant>,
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
    /// The last description offered, before the screen's codec was chosen in it.
    last_offer: Option<String>,
    /// It offered AV1 first on its screen: it can send it, and means to.
    screen_av1: bool,
    /// Its screen is to go out without AV1, someone being unable to play it.
    pub without_av1: bool,
    /// Whether the descriptions it has had say so.
    told_without_av1: bool,
    /// Since when nobody has lacked AV1, while its screen is still without it.
    pub lacking_gone: Option<Instant>,
    /// Its answers say that it cannot play AV1.
    pub no_av1: bool,
    /// It asked again for what it should receive: answer with a description even if nothing
    /// changed, so that it can say what it could not before.
    pub again: bool,
    cache_set: HashSet<Mid>,
    /// Resend stream to the stream it resends.
    resend_streams: HashMap<u32, u32>,
    /// Voice to this link leaves three times at once: see [`crate::voices::Listening::thrice`].
    pub thrice: bool,
    /// Voice packets written, and those (stream, number) still to leave again.
    voice_written: u64,
    repeats: HashSet<(u32, u16)>,
    resends: Resends,
    pub budget: RepairBudget,
    pub protection: Protection<Parity>,
    /// Parity packets per two video packets for now, and whether the link has room for any.
    pub halves: usize,
    pub room: bool,
    pub bwe: BandwidthController,
    pub pacer: Pacer<Queued>,
    /// When a packet of a screen's keyframe last left.
    pub keyframe_left: Option<Instant>,
    /// What the cameras chosen for this peer cost: kept for them in the pacer.
    pub camera_bps: u64,
    /// What the voice sent to this peer takes of its link, packet headers included.
    pub voice_wire_bps: u64,
    /// Since when this peer has had no voice to hear and every picture paused, or none that lasted.
    pub idle_since: Option<Instant>,
    /// Since when something has been going to it without a break.
    pub busy_since: Option<Instant>,
    /// When open microphones last left no room for any picture, and what their sound took.
    pub crowded_out: Option<Instant>,
    /// When a screen keyframe last began to hold the cameras back.
    pub crossing: Option<Instant>,
    pub voice_then: u64,
    /// Whether a paused picture is being sent to find out what the link carries.
    pub tried: bool,
    pub allocator: Allocator<Publication>,
    /// Set while the downlink loses so much that large layers would mostly arrive with holes: when
    /// it was last not calm.
    pub lossy: Option<Instant>,
    /// Set while it loses so much that the large camera picture would freeze more than the small
    /// one: a short round trip leaves time to send lost packets again, so this takes more loss
    /// than `lossy`. The same as `lossy` for a listener that is sent parity.
    pub small_cameras: Option<Instant>,
    /// What this listener's link would have to carry for everything to be sent at its best.
    pub want_bps: u64,
    /// What was on the way is gone, after a change of path or a long silence: the video it
    /// receives and the video it sends both need fresh keyframes.
    pub refresh: bool,
    /// The video it sends has a hole: ask it for keyframes as soon as some of it arrives.
    pub holed: bool,
    /// When anything last arrived, over whichever path.
    pub heard_at: Instant,
    /// Video has been sent to it since.
    pub unheard_video: bool,
    /// When a video packet of its own last arrived.
    pub video_at: Option<Instant>,
    pub path: PathTracker<(u8, SocketAddr)>,
    /// When anything last arrived over the path in use.
    pub path_heard: Instant,
    pub last_sent: Instant,
    pub highest_twcc: u64,
    pub next_timeout: Instant,
    pub traffic: Traffic,
    pub metrics: PeerMetrics,
    last_totals: Option<(Instant, u64, u64)>,
    /// Set by a test that wants a panic in this peer alone.
    #[cfg(test)]
    pub faulty: bool,
    /// Every RTP packet sent and received, in the clear, for the proving ground to count.
    #[cfg(test)]
    pub tap: Vec<crate::proving::Tapped>,
    /// `(ssrc, sequence number)` of the parity packets sent on request.
    #[cfg(test)]
    pub repairs: HashSet<(u32, u16)>,
    /// Packets the listener rebuilt from parity: a browser stops asking for those.
    #[cfg(test)]
    pub rebuilt: HashSet<(u32, u16)>,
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

/// The mids of the sections that name comfort noise.
fn cn_mids(sdp: &str) -> HashSet<Mid> {
    let cn = format!("a=rtpmap:{CN_PT} CN/8000");
    sdp.split("\nm=")
        .skip(1)
        // Comfort noise is often the last line of its section, whose line ending the split cut.
        .filter(|section| section.lines().any(|line| line.trim_end() == cn))
        .filter_map(|section| section.lines().find_map(|line| line.strip_prefix("a=mid:")))
        .map(|mid| Mid::from(mid.trim()))
        .collect()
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

/// The codecs, by name in lower case, that each section of a description lists.
fn codecs(sdp: &str) -> HashMap<Mid, Arc<HashSet<String>>> {
    let mut found = HashMap::new();
    for section in sdp.split("\nm=").skip(1) {
        let Some(mid) = section.lines().find_map(|line| line.strip_prefix("a=mid:")) else {
            continue;
        };
        let names = section.lines().filter_map(|line| {
            let (_, codec) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
            Some(codec.split('/').next()?.trim().to_ascii_lowercase())
        });
        found.insert(Mid::from(mid.trim()), Arc::new(names.collect()));
    }
    found
}

/// Leave each section named in `wanted` only the codecs named for it, and what resends them. A
/// section that would be left with none stays as it was. What a listener is offered is otherwise
/// every codec the server knows, kilobytes that a slow or lossy link takes long to bring.
fn only_codecs(sdp: &str, wanted: &HashMap<Mid, Arc<HashSet<String>>>) -> String {
    let mut lines: Vec<&str> = sdp.lines().collect();
    let starts: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].starts_with("m="))
        .collect();
    let mut media = Vec::new();
    let mut gone = vec![false; lines.len()];
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(lines.len());
        let section = &lines[start..end];
        let mid = section.iter().find_map(|line| line.strip_prefix("a=mid:"));
        let Some(names) = mid.and_then(|mid| wanted.get(&Mid::from(mid))) else {
            continue;
        };
        // (payload type, codec name)
        let listed: Vec<(&str, String)> = section
            .iter()
            .filter_map(|line| {
                let (pt, codec) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
                Some((pt, codec.split('/').next()?.to_ascii_lowercase()))
            })
            .collect();
        let mut drop: HashSet<&str> = listed
            .iter()
            .filter(|(_, name)| name != "rtx" && !names.contains(name))
            .map(|(pt, _)| *pt)
            .collect();
        if listed
            .iter()
            .all(|(pt, name)| name == "rtx" || drop.contains(pt))
        {
            continue;
        }
        let resends: Vec<&str> = section
            .iter()
            .filter_map(|line| {
                let (pt, of) = line.strip_prefix("a=fmtp:")?.split_once(" apt=")?;
                drop.contains(of.split(';').next()?.trim()).then_some(pt)
            })
            .collect();
        drop.extend(resends);
        for (i, line) in section.iter().enumerate() {
            let pt = ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix))
                .and_then(|rest| rest.split(' ').next());
            gone[start + i] = pt.is_some_and(|pt| drop.contains(pt));
        }
        let fields: Vec<&str> = section[0]
            .split(' ')
            .enumerate()
            .filter(|(i, field)| *i < 3 || !drop.contains(field))
            .map(|(_, field)| field)
            .collect();
        media.push((start, fields.join(" ")));
    }
    for (at, line) in &media {
        lines[*at] = line;
    }
    lines
        .iter()
        .zip(gone)
        .filter(|(_, gone)| !gone)
        .map(|(line, _)| format!("{line}\r\n"))
        .collect()
}

/// The offer as the stack is to read it: as if the peer meant to wait for us, so that we begin
/// the DTLS handshake. Whoever lost a flight sends it again when its own timer says, and a
/// browser doubles its timer each time: at 30% loss a join then took up to 20 s. Ours can be
/// sent again as often as the join needs (see `dtls`). A browser that answers our hello sends
/// its flight in one packet, where its own hello takes two, and each is one more that can be
/// lost. It is also half a round trip quicker.
fn we_begin_dtls(sdp: &str) -> String {
    sdp.replace("a=setup:actpass", "a=setup:passive")
}

/// The description as the peer is to read it: without `a=ice-lite`. We still only answer checks,
/// but told so, a browser nominates a path only on a later check, a second or more later on a long
/// round trip, and no DTLS answer can leave before a path is nominated. Without the line it
/// nominates with its first check.
fn without_ice_lite(sdp: &str) -> String {
    sdp.replace("a=ice-lite\r\n", "")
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
            .set_crypto_provider(Arc::new(crate::dtls::provider()))
            .set_rtp_mode(true)
            .set_ice_lite(true)
            // Per-packet send and feedback records, for our own bandwidth control.
            .enable_raw_packets(true)
            .set_send_buffer_video(1_024)
            .set_stats_interval(Some(STATS_INTERVAL));
        if let Some(certificate) = certificate() {
            config = config.set_dtls_cert(certificate);
        }
        config.extension_map().set(6, Extension::PlayoutDelay);
        config.codec_config().add_config(
            RED_PT.into(),
            None,
            Codec::Unknown,
            str0m::media::Frequency::FORTY_EIGHT_KHZ,
            Some(2),
            Default::default(),
        );
        config.codec_config().add_config(
            CN_PT.into(),
            None,
            Codec::Unknown,
            str0m::media::Frequency::EIGHT_KHZ,
            None,
            Default::default(),
        );
        config.codec_config().add_config(
            protect::RED_PT.into(),
            Some(protect::RED_RTX_PT.into()),
            Codec::Unknown,
            str0m::media::Frequency::NINETY_KHZ,
            None,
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
            offered: HashMap::new(),
            source_codecs: HashMap::new(),
            screens_live: HashSet::new(),
            red_mids: HashSet::new(),
            cn_mids: HashSet::new(),
            voice_channel: None,
            plain_voice: false,
            meters: HashMap::new(),
            rids: HashMap::new(),
            audio: HashMap::new(),
            listening: Listening::default(),
            recent: HashMap::new(),
            order: HashMap::new(),
            ufrags: VecDeque::new(),
            keyframe_asked: HashMap::new(),
            keyframe_came: HashMap::new(),
            keyframe_coming: HashMap::new(),
            requests: Requests::default(),
            video_streams: HashMap::new(),
            unwatched: HashSet::new(),
            blocked_notice: HashMap::new(),
            seen: HashSet::new(),
            subscriptions: HashMap::new(),
            pending: None,
            last_offer: None,
            screen_av1: false,
            without_av1: false,
            told_without_av1: false,
            lacking_gone: None,
            no_av1: false,
            again: false,
            cache_set: HashSet::new(),
            resend_streams: HashMap::new(),
            thrice: false,
            voice_written: 0,
            repeats: HashSet::new(),
            resends: Resends::default(),
            budget: RepairBudget::default(),
            protection: Protection::default(),
            halves: 0,
            room: false,
            bwe: BandwidthController::new(now),
            camera_bps: 0,
            voice_wire_bps: 0,
            pacer: Pacer::default(),
            keyframe_left: None,
            idle_since: None,
            busy_since: None,
            crowded_out: None,
            crossing: None,
            voice_then: 0,
            tried: false,
            allocator: Allocator::default(),
            lossy: None,
            small_cameras: None,
            want_bps: 0,
            refresh: false,
            holed: false,
            heard_at: now,
            unheard_video: false,
            video_at: None,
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
            faulty: false,
            #[cfg(test)]
            tap: Vec::new(),
            #[cfg(test)]
            repairs: HashSet::new(),
            #[cfg(test)]
            rebuilt: HashSet::new(),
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
        let offer = SdpOffer::from_sdp_string(&we_begin_dtls(sdp))
            .map_err(|e| Error::Media(format!("invalid SDP offer: {e}")))?;
        self.adopt_creds(sdp);
        let answer: SdpAnswer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| Error::Media(format!("failed to accept SDP offer: {e}")))?;
        self.offer_accepted = true;
        self.offered = codecs(sdp);
        if self.first_ufrag.is_none() {
            self.first_ufrag = self.remote_ufrag().map(str::to_string);
        }
        let mut answer = without_ice_lite(&answer.to_sdp_string());
        self.screen_av1 = screen::offers_av1_first(sdp, &self.screen_mids);
        answer = self.screen_codec(answer);
        // Only if the peer offered it under the number we use.
        Ok(if red_mids(sdp).is_empty() {
            answer
        } else {
            add_red(&answer)
        })
    }

    /// `sdp` with the screen's codec as it is to be: see [`screen`].
    fn screen_codec(&mut self, sdp: String) -> String {
        if !self.screen_av1 {
            return sdp;
        }
        self.told_without_av1 = self.without_av1;
        screen::choose(&sdp, &self.screen_mids, !self.without_av1)
    }

    /// Whether it is yet to be told of a change to its screen's codec.
    pub fn codec_untold(&self) -> bool {
        self.screen_av1 && self.without_av1 != self.told_without_av1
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
        if self.screen_mids.len() < MAX_PUBLICATIONS {
            self.screen_mids.insert(mid);
        }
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
        if self.inbound.len() < MAX_PUBLICATIONS {
            self.inbound.entry(mid).or_insert(kind);
        }
    }

    /// An offer is out and its answer not yet in.
    pub fn offer_in_flight(&self) -> bool {
        self.pending.is_some()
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
        let fresh: Vec<(&Publication, TrackKind)> = publications
            .iter()
            .filter(|(source, _)| &*source.0 != id && !self.subscriptions.contains_key(*source))
            .map(|(source, kind)| (source, *kind))
            .collect();
        // str0m draws a random mid of three characters for each and does not compare those of one
        // offer with each other. A browser refuses the whole offer if two are the same, which in
        // a large room would happen to about one joiner in a hundred: then draw them all again.
        let untold = self.codec_untold();
        let (mut api, added) = loop {
            let mut api = self.rtc.sdp_api();
            let mut mids = HashSet::new();
            let added: Vec<(Publication, Mid, TrackKind)> = fresh
                .iter()
                .map(|&(source, kind)| {
                    let media = match kind {
                        TrackKind::Audio => MediaKind::Audio,
                        _ => MediaKind::Video,
                    };
                    // A browser plays what shares a stream in step: a late picture would hold the
                    // voice back, and voice held for its repairs would hold back the picture.
                    let stream = Some(match kind {
                        TrackKind::Audio => source.0.to_string(),
                        TrackKind::Camera => format!("{}-camera", source.0),
                        TrackKind::Screen => format!("{}-screen", source.0),
                    });
                    let mid = api.add_media(media, Direction::SendOnly, stream, None, None);
                    (source.clone(), mid, kind)
                })
                .collect();
            if added.iter().all(|(_, mid, _)| mids.insert(*mid)) {
                break (api, added);
            }
        };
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
        tracks.extend(added);
        let again = std::mem::take(&mut self.again);
        // A change of codec alone, or a listener asking, changes nothing str0m knows of: the
        // last description goes again. One that was never offered anything gets a section that
        // carries nothing.
        let repeat = match api.has_changes() {
            false if again || untold => self.last_offer.clone(),
            _ => None,
        };
        let (sdp, offer) = match repeat {
            Some(sdp) => (sdp, None),
            None => {
                if !api.has_changes() && untold {
                    api.add_media(MediaKind::Video, Direction::Inactive, None, None, None);
                }
                let (offer, pending) = api.apply()?;
                let wanted = tracks
                    .iter()
                    .filter_map(|(source, mid, _)| {
                        Some((*mid, self.source_codecs.get(source)?.clone()))
                    })
                    .collect();
                let offered = only_codecs(&offer.to_sdp_string(), &wanted);
                let mut sdp = without_ice_lite(&add_cn(&add_red(&offered)));
                if self.parity_numbers_free() {
                    sdp = protect::add_parity(&sdp, "a=sendonly");
                }
                self.last_offer = Some(sdp.clone());
                (sdp, Some(pending))
            }
        };
        let sdp = self.screen_codec(sdp);
        self.pending = Some(PendingOffer {
            offer,
            sdp: sdp.clone(),
            tracks: tracks.clone(),
            sent_at: now,
        });
        Some(Self::offer_event(id, sdp, &tracks))
    }

    /// str0m moves a payload type of ours if the peer's offer used its number for a codec of its
    /// own; then there is no parity for this peer, since what was sent under it would be dropped.
    fn parity_numbers_free(&self) -> bool {
        self.rtc.codec_config().params().iter().any(|p| {
            p.pt() == protect::RED_PT.into() && p.resend() == Some(protect::RED_RTX_PT.into())
        })
    }

    fn offer_event(id: &str, sdp: String, tracks: &[(Publication, Mid, TrackKind)]) -> Event {
        let tracks = tracks
            .iter()
            .map(|(source, mid, kind)| Track {
                peer: source.0.to_string(),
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
        self.cn_mids = cn_mids(sdp);
        self.plain_voice = sdp.lines().any(|line| line == "a=x-omnirtc-plain-voice");
        if self.parity_numbers_free() {
            self.protection.negotiated(sdp);
        }
        self.no_av1 |= screen::lacks_av1(&pending.sdp, sdp);
        // What this answer ends, with the SSRC each goes out under.
        let mut gone = Vec::new();
        for (source, sub) in &self.subscriptions {
            if !pending.tracks.iter().any(|(kept, ..)| kept == source) {
                let mut api = self.rtc.direct_api();
                let ssrc = api.stream_tx_by_mid(sub.mid, None).map(|s| s.ssrc());
                gone.push((source.clone(), sub.mid, ssrc));
            }
        }
        if let Some(offer) = pending.offer
            && let Err(error) = self.rtc.sdp_api().accept_answer(offer, answer)
        {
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
                    bundle: Bundle::default(),
                    rewind: Rewind::default(),
                }
            });
            self.subscriptions.insert(source, subscription);
        }
        for (source, mid, ssrc) in gone {
            self.forget_sent(&source, mid, ssrc);
        }
        Ok(added)
    }

    /// Free what was kept to send `source`, which this peer no longer receives: someone who stays
    /// while others come and go would gather a resend log for every one of them.
    fn forget_sent(&mut self, source: &Publication, mid: Mid, ssrc: Option<Ssrc>) {
        for class in 0..2 {
            // A packet that left later would start a new log.
            self.pacer.retain(class, |packet| packet.source != *source);
        }
        self.protection.forget(mid);
        self.cache_set.remove(&mid);
        let Some(ssrc) = ssrc else { return };
        self.resends.forget(*ssrc);
        self.resend_streams.retain(|_, original| *original != *ssrc);
        // The stack's own cache ages out only as packets are added to it.
        if let Some(stream) = self.rtc.direct_api().stream_tx(&ssrc) {
            stream.set_rtx_cache(1, Duration::ZERO, None);
        }
    }

    /// How much is held for resending: streams of resends, and sections with a cache.
    #[cfg(test)]
    pub fn kept_for_resends(&self) -> (usize, usize) {
        (self.resend_streams.len(), self.cache_set.len())
    }

    /// Ask the publisher of `mid` for a keyframe on one layer, at most once in the interval for
    /// its kind.
    pub fn request_keyframe(&mut self, mid: Mid, rank: u8, now: Instant) {
        let apart = match self.inbound.get(&mid) {
            Some(TrackKind::Screen) => SCREEN_KEYFRAME_INTERVAL,
            Some(TrackKind::Camera) => KEYFRAME_INTERVAL,
            _ => return,
        };
        let since = |at: Instant| now.saturating_duration_since(at);
        // A layer nothing has come on yet is asked for over the stream as a whole, which
        // makes the one that is sent start again.
        let seen = self.rids.contains_key(&(mid, rank));
        let coming = self.keyframe_coming.iter().any(|(&(of, layer), &at)| {
            of == mid && (layer == rank || !seen) && since(at) < KEYFRAME_STALLED
        });
        if coming {
            return;
        }
        if let Some(&asked) = self.keyframe_asked.get(&(mid, rank)) {
            let settled = self
                .keyframe_came
                .get(&(mid, rank))
                .is_some_and(|&came| came > asked && since(came) >= KEYFRAME_INTERVAL);
            if since(asked) < apart && !settled {
                return;
            }
        }
        let rid = self.rids.get(&(mid, rank)).copied().flatten();
        if let Some(stream) = self.rtc.direct_api().stream_rx_by_mid(mid, rid) {
            stream.request_keyframe(KeyframeRequestKind::Pli);
            self.keyframe_asked.insert((mid, rank), now);
            self.next_timeout = now;
        }
    }

    #[cfg(test)]
    pub fn ssrc_of(&mut self, mid: Mid) -> u32 {
        let mut api = self.rtc.direct_api();
        api.stream_tx_by_mid(mid, None).map_or(0, |s| *s.ssrc())
    }

    /// A packet came on this video stream, which replaces any other that carried the layer.
    pub fn watch_stream(&mut self, ssrc: u32, mid: Mid, rank: u8) {
        if self.video_streams.contains_key(&ssrc) {
            return;
        }
        let (requests, order) = (&mut self.requests, &mut self.order);
        self.video_streams.retain(|&old, layer| {
            let replaced = *layer == (mid, rank);
            if replaced {
                requests.forget(old);
                order.remove(&(mid, old));
            }
            !replaced
        });
        self.video_streams.insert(ssrc, (mid, rank));
    }

    /// How long what follows a gap in this publisher's camera is kept back for it.
    pub fn worth_waiting(&self, now: Instant) -> Duration {
        self.requests.worth_waiting(now)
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
        // Cameras only: a screen's keyframe costs a narrow link more than the wait does.
        let lost: Vec<(Mid, u8)> = self
            .requests
            .take_lost()
            .into_iter()
            .filter_map(|ssrc| self.video_streams.get(&ssrc).copied())
            .filter(|(mid, _)| self.inbound.get(mid) == Some(&TrackKind::Camera))
            .collect();
        for &(mid, rank) in &lost {
            self.request_keyframe(mid, rank, now);
        }
        if due.is_empty() {
            return !lost.is_empty();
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
    pub fn write(&mut self, packet: Queued, nackable: bool, now: Instant) {
        let mut api = self.rtc.direct_api();
        let Some(stream) = api.stream_tx_by_mid(packet.mid, None) else {
            return;
        };
        let ssrc = *stream.ssrc();
        // Which streams resend which, and so which carry video.
        if packet.priority != Priority::Voice
            && let Some(rtx) = stream.rtx()
        {
            self.resend_streams.insert(*rtx, ssrc);
        }
        self.unheard_video |= packet.priority != Priority::Voice;
        if packet.priority == Priority::Voice && self.thrice {
            self.voice_written += 1;
            if !crate::voices::probes(self.voice_written, self.bwe.sample()) {
                self.repeats.insert((ssrc, packet.seq as u16));
            }
        } else if !self.thrice {
            // Those the pacer dropped never leave.
            self.repeats.clear();
        }
        if nackable {
            if self.cache_set.insert(packet.mid) {
                // str0m answers every request; which answers go out is decided in `sending`,
                // as they leave.
                stream.set_rtx_cache(1_024, Duration::from_secs(3), None);
            }
            // A keyframe is worth a resend however long it queued here: without it there is no
            // picture until another has crossed the same link. So it ages from when it left.
            let born = match packet.priority {
                Priority::Keyframe => now,
                _ => packet.received_at,
            };
            self.resends
                .sent(ssrc, packet.seq as u16, packet.priority, born);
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

    /// Whether this packet, now leaving, is to leave again.
    pub fn take_again(&mut self, header: &RtpHeader) -> bool {
        self.repeats.remove(&(*header.ssrc, header.sequence_number))
    }

    /// str0m is about to send this packet. `false` to hold it back: it is a resend that is not
    /// worth making.
    pub fn sending(&mut self, header: &RtpHeader, packet: &[u8], now: Instant) -> bool {
        let number = header.ext_vals.transport_cc;
        let ssrc = *header.ssrc;
        let Some(&original) = self.resend_streams.get(&ssrc) else {
            if let Some(number) = number {
                self.resends.numbered(ssrc, header.sequence_number, number);
            }
            // Voice is counted where its copies are decided, parity where it was granted.
            let parity = *header.payload_type == protect::RED_PT
                && packet
                    .get(header.header_len)
                    .is_some_and(|inner| inner & 0x7f == protect::PARITY_PT);
            if !parity && header.ext_vals.audio_level.is_none() && self.is_video(ssrc) {
                self.budget.media(false, packet.len(), now);
            }
            return true;
        };
        // A resend starts with the sequence number of what it resends.
        let Some(&[high, low]) = packet.get(header.header_len..header.header_len + 2) else {
            return true;
        };
        self.budget.set_link(self.link_bps());
        let round_trip = self.metrics.rtt_ms.map(Duration::from_millis);
        let verdict = self.resends.request(
            original,
            u16::from_be_bytes([high, low]),
            number,
            packet.len(),
            round_trip,
            self.bwe.loss() <= QUIET_LOSS && self.bwe.reorders(now),
            self.lossy.is_some(),
            &mut self.budget,
            now,
        );
        verdict == Verdict::Send
    }

    /// The receiver reported the packet with this transport-wide number.
    pub fn delivered(&mut self, number: u16) {
        self.resends.arrived(number);
    }

    /// Whether emergency repair acts for this listener: it is on, and the downlink counts as
    /// lossy. A healthier one is served as usual, so that it can be turned on for everyone.
    pub fn in_emergency(&self) -> bool {
        self.budget.emergency() && self.lossy.is_some()
    }

    /// What repair may count on the link carrying. In an emergency on a link losing much, more
    /// than the estimate: that follows what arrives, well under what such a link takes, and
    /// held to it repair is starved where it is wanted most.
    pub fn link_bps(&self) -> u64 {
        let loss = self.bwe.loss();
        let more = match self.in_emergency() {
            // Half as much again on top of what is lost on the way.
            true => 1.5 / (1.0 - loss.min(0.5)),
            false => 1.0,
        };
        (self.bwe.estimate_bps() as f32 * more) as u64
    }

    fn is_video(&self, ssrc: u32) -> bool {
        self.resend_streams
            .values()
            .any(|&original| original == ssrc)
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
            let headers = self.traffic.voice_packets * (HEADERS_BPS / 50);
            self.voice_wire_bps = ao + (headers as f64 / seconds) as u64;
        }
        self.traffic = Traffic {
            bytes: [0; 4],
            voice_packets: 0,
            since: Some(at),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_peer_cannot_publish_or_mark_without_limit() {
        let udp = "192.0.2.1:4000".parse().unwrap();
        let mut peer = Peer::new(1, false, udp, None, Instant::now()).unwrap();
        for n in 0..1_000 {
            let mid = format!("m{n}");
            peer.publishes(Mid::from(mid.as_str()), false);
            peer.mark_screen(&mid);
        }
        assert_eq!(peer.inbound.len(), MAX_PUBLICATIONS);
        assert_eq!(peer.screen_mids.len(), MAX_PUBLICATIONS);
    }

    #[test]
    fn no_two_tracks_of_an_offer_share_a_mid() {
        let udp = "192.0.2.1:4000".parse().unwrap();
        let now = Instant::now();
        let publications: HashMap<Publication, TrackKind> = (0..400)
            .map(|n| {
                (
                    (format!("p{n}").into(), n, Mid::from("a")),
                    TrackKind::Audio,
                )
            })
            .collect();
        // Left to chance, about every third of these offers has a mid twice.
        for _ in 0..40 {
            let mut peer = Peer::new(1, false, udp, None, now).unwrap();
            peer.ready = true;
            peer.offer("me", &publications, now).unwrap();
            let tracks = peer.pending.unwrap().tracks;
            let mids: HashSet<Mid> = tracks.iter().map(|track| track.1).collect();
            assert_eq!((tracks.len(), mids.len()), (400, 400));
        }
    }

    #[test]
    fn a_section_keeps_only_the_codecs_wanted_of_it() {
        let sdp = "v=0\r\nm=video 9 X 96 97 98 99 120\r\na=mid:v\r\na=rtpmap:96 VP8/90000\r\n\
                   a=rtcp-fb:96 nack\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
                   a=rtpmap:98 H264/90000\r\na=fmtp:98 packetization-mode=1\r\na=rtcp-fb:98 nack\r\n\
                   a=rtpmap:99 rtx/90000\r\na=fmtp:99 apt=98\r\n\
                   m=audio 9 X 111\r\na=mid:a\r\na=rtpmap:111 opus/48000/2\r\n";
        let wanted = codecs(
            "v=0\r\nm=video 9 X 100\r\na=mid:v\r\na=rtpmap:100 vp8/90000\r\n\
             m=audio 9 X 0\r\na=mid:a\r\na=rtpmap:0 PCMU/8000\r\n",
        );
        assert_eq!(
            only_codecs(sdp, &wanted),
            // A payload type no line names is left alone, and so is a section with none wanted.
            "v=0\r\nm=video 9 X 96 97 120\r\na=mid:v\r\na=rtpmap:96 VP8/90000\r\n\
             a=rtcp-fb:96 nack\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
             m=audio 9 X 111\r\na=mid:a\r\na=rtpmap:111 opus/48000/2\r\n"
        );
        assert_eq!(only_codecs(sdp, &HashMap::new()), sdp);
    }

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
        let answer = "v=0\r\nm=audio 9 X 13\r\na=mid:a\r\na=rtpmap:13 CN/8000\r\nm=video 9 X 96\r\na=mid:v\r\n";
        assert_eq!(cn_mids(answer), HashSet::from([Mid::from("a")]));
    }
}
