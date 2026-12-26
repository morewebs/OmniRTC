//! The call itself: two str0m clients and the room, a millisecond at a time.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use omnirtc_sim::profiles::{Action, Profile};
use omnirtc_sim::{LinkConfig, Pipe};
use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::Codec;
use str0m::media::{
    Direction, KeyframeRequestKind, MediaKind, Mid, Rid, Simulcast, SimulcastLayer,
};
use str0m::net::{Protocol, Receive};
use str0m::rtp::rtcp::Rtcp;
use str0m::rtp::{ExtensionValues, RawPacket, SeqNo, Ssrc};
use str0m::{Candidate, Event as RtcEvent, IceCreds, Input, Output, Rtc};

use super::media::{self, About, CAMERA, Encoder, Part, SCREEN, Viewer, Voice};
use super::recover::{self, Receiver};
use super::score::{self, Ledger, Score, Tapped, Types, Unit, Video};
use super::{Options, Side};
use crate::peer::{RED_PT, add_red};
use crate::protect;
use crate::room::Out;
use crate::{Event, Permissions, Room};

const SERVER: &str = "192.0.2.1:4000";
const SPEAKER: usize = 0;
const LISTENER: usize = 1;
/// The speaker, the listener, then whoever else is in the call with a microphone open.
fn name(who: usize) -> String {
    ["a", "b"]
        .get(who)
        .map_or_else(|| format!("p{who}"), |n| n.to_string())
}
const STEP_US: u64 = 1_000;
/// How often the real server ticks its rooms.
const TICK_US: u64 = 5_000;
/// The call settles on a clean network, then meets the profile, then is measured.
const PROFILE_FROM_US: u64 = 2_000_000;
const MEASURE_FROM_US: u64 = PROFILE_FROM_US + 5_000_000;
/// `MediaConnection` (`recovery.js`): silence that means the path is dead, the time between
/// attempts (before the first, the second and the rest), and the caution after a path that was
/// only late.
const SILENT_US: u64 = 250_000;
const GAPS_US: [u64; 3] = [1_200_000, 2_500_000, 1_500_000];
const PATIENT_SILENT_US: u64 = 2_500_000;
const PATIENT_FOR_US: u64 = 60_000_000;
/// str0m repeats a resend request every 33 ms, five times, however long the round trip is; a
/// browser asks about once per round trip. So the listener's timers run on this grid, which is
/// also how often browsers send transport feedback.
const LISTENER_TIMERS_US: u64 = 100_000;
/// libwebrtc asks for a keyframe when nothing has decoded for this long.
const STUCK_US: u64 = 3_000_000;
/// libwebrtc does not resend a packet again within a round trip (here: the delay both ways),
/// see its `RtpPacketHistory::VerifyRtt`; str0m answers every request.
const PUBLISHER_ROUND_TRIP_US: u64 = 80_000;

struct Client {
    rtc: Rtc,
    /// The address of the candidate its stack knows.
    local: SocketAddr,
    /// Where it really is: changes when it moves to another network.
    public: SocketAddr,
    up: Pipe<(SocketAddr, Vec<u8>)>,
    down: Pipe<(SocketAddr, Vec<u8>)>,
    connected: bool,
    heard_us: u64,
    restarted_us: u64,
    /// Restarts since anything arrived.
    restarts: usize,
    /// The address it gave up on, until something arrives again.
    gave_up: Option<SocketAddr>,
    patient_until_us: u64,
}

impl Client {
    /// An ICE restart: a new username, and on another network a new candidate, which is checked
    /// at once. (To str0m's stack the old address would otherwise stay the one to use.)
    fn restart(&mut self) {
        let mut api = self.rtc.direct_api();
        api.set_local_ice_credentials(IceCreds::new());
        if self.public != self.local {
            api.invalidate_candidate(&candidate(self.local));
            self.local = self.public;
            self.rtc.add_local_candidate(candidate(self.local));
        }
    }
}

fn candidate(addr: SocketAddr) -> Candidate {
    Candidate::host(addr, Protocol::Udp).unwrap()
}

/// One outgoing RTP stream of the speaker.
struct Track {
    mid: Mid,
    rid: Option<Rid>,
    seq: u64,
    encoder: Encoder,
}

/// One open microphone.
struct Mic {
    who: usize,
    audio: Mid,
    seq: u64,
    voice: Voice,
    /// Somebody is speaking into it; otherwise it sends the noise of a quiet room.
    talks: bool,
}

/// One incoming video stream of the listener.
#[derive(Default)]
struct Incoming {
    source: u8,
    first_us: u64,
    last_us: u64,
    decoded_us: Option<u64>,
    asked_us: u64,
}

pub struct Net {
    room: Room,
    clients: Vec<Client>,
    profile: Profile,
    /// Who is on the bad network.
    bad: usize,
    start: Instant,
    now_us: u64,
    types: Types,

    /// The speaker's, then those of the others in the call.
    mics: Vec<Mic>,
    tracks: Vec<Track>,
    /// The listener never asks for a packet again.
    no_resends: bool,
    /// Quiet microphones send what a muted track does: a few bytes a frame.
    muted: bool,
    /// From then on every microphone is closed.
    close_mics_us: Option<u64>,
    /// `(every, for)`: all the talking stops now and then.
    pauses_us: Option<(u64, u64)>,
    /// A voice frame arriving later than this is not heard.
    playout_us: u64,

    viewer: Viewer,
    incoming: HashMap<u32, Incoming>,
    /// `(number, when)` of every voice frame spoken, and when each was first received.
    spoken: Vec<(u32, u64)>,
    heard: HashMap<u32, u64>,
    ledger: Ledger,
    diag: std::collections::HashMap<u64, [u64; 7]>,
    /// Which unit each of the listener's sequence numbers carried.
    numbers: HashMap<(u32, u16), Unit>,
    conflicts: usize,
    rebuilt: usize,
    /// Sum and count of estimate samples, and of their ratios to the link's rate.
    estimate: (f64, u32),
    ratio: (f64, u32),
    /// When the network last came back or changed, and how long voice took to follow.
    restored_us: Option<u64>,
    back_us: Option<u64>,
    options: Options,
    /// Every wrapped video packet the listener was sent, by `(ssrc, seq)`, as it receives it.
    wire: HashMap<(u32, u16), Vec<u8>>,
    /// The sequence number each parity packet was first sent under, with its stream and payload,
    /// to tell which stream a resent one repairs.
    parity: Vec<(u16, u32, Vec<u8>)>,
    /// The listener's ids of the extensions that are zeroed for parity.
    mutable: Vec<u8>,
    recovery: HashMap<u32, Receiver>,
    /// Base-layer video packets sent to the listener while measuring.
    base: HashSet<(Part, u16)>,
    /// Video packets that got there without being asked for.
    unasked: HashSet<Part>,
    moved_us: Option<u64>,
    asked_us: Option<u64>,
    /// When the speaker was asked for each `(stream, number)`, and when it last sent it again.
    asked: HashMap<(u32, u16), Vec<u64>>,
    resent: HashMap<(u32, u16), u64>,
    /// Whether the speaker's screen is shared; its sender is negotiated either way.
    pub sharing: bool,
    /// Spans, in microseconds, in which the speaker's encoder leaves the large camera layer
    /// out, as a browser does when its estimate of the uplink falls.
    pub small_only: Vec<(u64, u64)>,
    last_step_us: Option<u64>,
}

impl Net {
    pub fn new(profile: &Profile, side: Side, seed: u64, options: Options) -> Self {
        Self::with_video(profile, side, seed, options, side == Side::Listener)
    }

    /// As [`Net::new`], choosing whether the speaker publishes camera and screen as well.
    pub fn with_video(
        profile: &Profile,
        side: Side,
        seed: u64,
        options: Options,
        video: bool,
    ) -> Self {
        let mut net = Net {
            room: Room::new(SERVER.parse().unwrap(), None, true),
            clients: Vec::new(),
            profile: profile.clone(),
            bad: match side {
                Side::Speaker => SPEAKER,
                Side::Listener => LISTENER,
            },
            start: Instant::now(),
            now_us: 0,
            types: Types::default(),
            mics: Vec::new(),
            tracks: Vec::new(),
            muted: false,
            no_resends: false,
            close_mics_us: None,
            pauses_us: None,
            playout_us: score::PLAYOUT_US,
            viewer: Viewer::default(),
            incoming: HashMap::new(),
            spoken: Vec::new(),
            heard: HashMap::new(),
            ledger: Ledger::default(),
            diag: Default::default(),
            numbers: HashMap::new(),
            conflicts: 0,
            rebuilt: 0,
            estimate: (0.0, 0),
            ratio: (0.0, 0),
            restored_us: None,
            back_us: None,
            options,
            wire: HashMap::new(),
            parity: Vec::new(),
            mutable: Vec::new(),
            recovery: HashMap::new(),
            base: HashSet::new(),
            unasked: HashSet::new(),
            moved_us: None,
            asked_us: None,
            asked: HashMap::new(),
            resent: HashMap::new(),
            sharing: true,
            small_only: Vec::new(),
            last_step_us: None,
        };
        net.room.set_video_parity(options.parity);
        net.room.no_resends = !options.resends;
        net.join(SPEAKER, seed, video);
        net.join(LISTENER, seed, false);
        net
    }

    /// Someone else in the call, on a good network, with only a microphone.
    pub fn add_mic(&mut self, seed: u64, talks: bool) {
        let who = self.clients.len();
        self.join(who, seed, false);
        self.mics.last_mut().unwrap().talks = talks;
    }

    /// The listener's browser does not ask for packets again.
    pub fn no_resends(&mut self) {
        self.no_resends = true;
    }

    /// The open microphones nobody speaks into are muted ones.
    pub fn mute_quiet_mics(&mut self) {
        self.muted = true;
    }

    /// Everyone stops sending sound this long into the measurement.
    pub fn close_mics_after(&mut self, us: u64) {
        self.close_mics_us = Some(MEASURE_FROM_US + us);
    }

    /// How far back the speaker's copies reach, in frames.
    pub fn copies_back(&mut self, back: &'static [u64]) {
        self.mics[0].voice.back = back;
    }

    /// Every microphone sends nothing for the last `quiet` seconds of every `every`.
    pub fn pause_mics(&mut self, every: u64, quiet: u64) {
        self.pauses_us = Some((every * 1_000_000, quiet * 1_000_000));
    }

    /// Count as heard only what arrives within `ms` of being spoken.
    pub fn playout_ms(&mut self, ms: u64) {
        self.playout_us = ms * 1_000;
    }

    /// Take the camera and screen away: a call with voice only.
    /// Every microphone sends what the client's voice channel sends.
    pub fn channel_voice(&mut self) {
        for mic in &mut self.mics {
            mic.voice.channel = true;
        }
    }

    pub fn voice_only(&mut self) {
        self.tracks.clear();
    }

    /// Join offering a voice track, and camera and screen if `video`.
    fn join(&mut self, who: usize, seed: u64, video: bool) {
        let local: SocketAddr = format!("198.51.100.{}:5000", who + 1).parse().unwrap();
        let mut config = Rtc::builder().set_rtp_mode(true).enable_raw_packets(true);
        config.codec_config().add_config(
            RED_PT.into(),
            None,
            Codec::Unknown,
            str0m::media::Frequency::FORTY_EIGHT_KHZ,
            Some(2),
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
        let mut rtc = config.build(self.start);
        rtc.add_local_candidate(candidate(local));
        let name = &name(who);
        self.room
            .add_peer(name, Permissions::all(), false, self.start)
            .unwrap();
        let mut api = rtc.sdp_api();
        let audio = api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let mut videos = Vec::new();
        if video {
            let mut layers = Simulcast::new();
            layers.add_send_layer(SimulcastLayer::new("l"));
            layers.add_send_layer(SimulcastLayer::new("h"));
            let camera = api.add_media(
                MediaKind::Video,
                Direction::SendOnly,
                None,
                None,
                Some(layers),
            );
            let mut layers = Simulcast::new();
            layers.add_send_layer(SimulcastLayer::new("l"));
            layers.add_send_layer(SimulcastLayer::new("h"));
            let screen = api.add_media(
                MediaKind::Video,
                Direction::SendOnly,
                None,
                None,
                Some(layers),
            );
            videos = vec![camera, screen];
        }
        let (offer, pending) = api.apply().unwrap();
        if let [camera, screen] = videos[..] {
            self.room.mark_screen_share_mid(name, &screen.to_string());
            let track = |mid, rid: Option<&str>, encoder| Track {
                mid,
                rid: rid.map(Rid::from),
                seq: 0,
                encoder,
            };
            // The bit rates, frame rates and layers `MediaConnection` asks the browser for.
            self.tracks = vec![
                track(
                    camera,
                    Some("l"),
                    Encoder::new(CAMERA, 0, 120_000, 15, &[0, 1]),
                ),
                track(
                    camera,
                    Some("h"),
                    Encoder::new(CAMERA, 2, 600_000, 24, &[0, 1]),
                ),
                // A screen of text, as measured in a browser: little between its keyframes,
                // each of which is seconds of a slow link.
                track(screen, Some("l"), Encoder::new(SCREEN, 0, 100_000, 3, &[0])),
                track(
                    screen,
                    Some("h"),
                    Encoder::new(SCREEN, 2, 600_000, 10, &[0, 2, 1, 2]),
                ),
            ];
        }
        if self.options.text_screen {
            // As measured in a browser showing a scrolling page of text.
            for (track, (bps, keyframe_bytes)) in self
                .tracks
                .iter_mut()
                .filter(|track| track.encoder.source == SCREEN)
                .zip([(60_000, 50_000), (150_000, 120_000)])
            {
                track.encoder.set_cost(bps, keyframe_bytes);
            }
        }
        let answer = self
            .room
            .accept_offer(name, &add_red(&offer.to_sdp_string()))
            .unwrap();
        rtc.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap())
            .unwrap();
        if who != LISTENER {
            self.mics.push(Mic {
                who,
                audio,
                seq: 0,
                voice: Voice::default(),
                talks: true,
            });
        } else {
            // Both ends negotiate the same numbers.
            for params in rtc.codec_config().params() {
                let pt = *params.pt();
                match params.spec().codec {
                    Codec::Opus => self.types.opus = pt,
                    Codec::Unknown if params.resend().is_some() => {}
                    Codec::Unknown => self.types.red = pt,
                    _ => {
                        if let Some(resend) = params.resend() {
                            self.types.video.push(pt);
                            self.types.resend.push(*resend);
                        }
                    }
                }
            }
        }
        let seed = seed * 8 + who as u64 * 2;
        // How far away a network is holds from the first packet; the rest of the profile later.
        let mut link = LinkConfig::default();
        if who == self.bad {
            link.delay_us = self.profile.link.delay_us;
        }
        self.clients.push(Client {
            rtc,
            local,
            public: local,
            up: Pipe::new(link.clone(), seed),
            down: Pipe::new(link, seed + 1),
            connected: false,
            heard_us: 0,
            restarted_us: 0,
            restarts: 0,
            gave_up: None,
            patient_until_us: 0,
        });
    }

    fn at(&self) -> Instant {
        self.start + Duration::from_micros(self.now_us)
    }

    pub fn run(mut self) -> Score {
        let end = MEASURE_FROM_US + self.profile.duration_us;
        let steps = std::mem::take(&mut self.profile.steps);
        let mut steps = steps.into_iter().peekable();
        let mut subscribed = false;
        // A second more so that what was sent last can still arrive.
        while self.now_us < end + 1_000_000 {
            self.now_us += STEP_US;
            if self.now_us == PROFILE_FROM_US {
                self.set_link(self.profile.link.clone());
                // In the middle of the call, as an operator would.
                self.room.set_emergency_repair(self.options.emergency);
            }
            while let Some((_, action)) =
                steps.next_if(|(at, _)| MEASURE_FROM_US + at <= self.now_us)
            {
                self.last_step_us = Some(self.now_us);
                self.apply(action);
            }
            if !subscribed && self.clients.iter().all(|c| c.connected) {
                self.room.subscribe(&name(LISTENER)).unwrap();
                subscribed = true;
            }
            self.publish();
            for who in 0..self.clients.len() {
                self.client(who);
            }
            self.server();
            if self.now_us.is_multiple_of(100_000) {
                self.watch(end);
            }
        }
        self.score(end)
    }

    fn set_link(&mut self, mut config: LinkConfig) {
        if let Some(delay) = self.options.delay_us {
            config.delay_us = delay;
        }
        if let Some(rate) = self.options.rate_bps {
            config.rate_bps = Some(rate);
            config.queue_us = 500_000;
        }
        let client = &mut self.clients[self.bad];
        client.up.link.config = config.clone();
        client.down.link.config = config;
    }

    fn apply(&mut self, action: Action) {
        let client = &mut self.clients[self.bad];
        match action {
            Action::Set(config) => self.set_link(config),
            Action::Down => (client.up.link.down, client.down.link.down) = (true, true),
            Action::Up => {
                (client.up.link.down, client.down.link.down) = (false, false);
                self.restored_us = Some(self.now_us);
            }
            Action::NewPath => {
                client.public = "203.0.113.7:6000".parse().unwrap();
                // What was on its way over the old network is gone.
                for pipe in [&mut client.up, &mut client.down] {
                    pipe.deliver(u64::MAX - 1);
                }
                self.restored_us = Some(self.now_us);
                self.moved_us = Some(self.now_us);
            }
        }
    }

    /// The speaker's microphone, camera and screen.
    fn publish(&mut self) {
        let now = self.at();
        let now_us = self.now_us;
        let paused = self
            .pauses_us
            .is_some_and(|(every, quiet)| now_us % every >= every - quiet);
        let closed = paused || self.close_mics_us.is_some_and(|at| now_us >= at);
        for (i, mic) in self.mics.iter_mut().enumerate().filter(|_| !closed) {
            let client = &mut self.clients[mic.who];
            // People do not speak in step: each microphone's frames fall elsewhere in the 20 ms.
            if !client.connected || now_us % 20_000 != (i as u64 * 7_000) % 20_000 {
                continue;
            }
            let mut api = client.rtc.direct_api();
            let Some(stream) = api.stream_tx_by_mid(mic.audio, None) else {
                continue;
            };
            // Each microphone numbers its frames apart from the others'.
            let n = (i as u32) << 24 | (now_us / 20_000) as u32;
            let (timestamp, mut payload) = mic.voice.packet(self.types.opus, n);
            if self.muted && !mic.talks {
                // Opus of digital silence, on its own in the redundant wrapping. The channel's
                // is as short, and keeps a number so that it can be counted.
                payload = vec![self.types.opus, 0x78, 0xff, 0xfe];
                if mic.voice.channel {
                    let frame = media::voice_frame(n);
                    payload = vec![self.types.opus];
                    payload.extend(media::channel_packet(&frame[..6]));
                }
            }
            if mic.talks {
                self.spoken.push((n, now_us));
            }
            mic.seq += 1;
            let ext = ExtensionValues {
                audio_level: Some(if mic.talks { -20 - i as i8 } else { -90 }),
                voice_activity: Some(mic.talks),
                ..ExtensionValues::default()
            };
            let _ = stream.write_rtp(
                self.types.red.into(),
                SeqNo::from(mic.seq),
                timestamp,
                now,
                false,
                ext,
                false,
                payload,
            );
        }
        if !self.clients[SPEAKER].connected {
            return;
        }
        let mut api = self.clients[SPEAKER].rtc.direct_api();
        for track in &mut self.tracks {
            if now_us < track.encoder.next_us || (track.rid.is_none() && !self.sharing) {
                continue;
            }
            let left_out = track.rid == Some(Rid::from("h"))
                && track.encoder.source == CAMERA
                && self
                    .small_only
                    .iter()
                    .any(|span| (span.0..span.1).contains(&now_us));
            if left_out {
                continue;
            }
            let Some(stream) = api.stream_tx_by_mid(track.mid, track.rid) else {
                continue;
            };
            if track.seq == 0 {
                stream.set_rtx_cache(1_024, Duration::from_secs(3), None);
            }
            let payloads = track.encoder.frame(now_us);
            let last = payloads.len() - 1;
            for (i, payload) in payloads.into_iter().enumerate() {
                track.seq += 1;
                let _ = stream.write_rtp(
                    self.types.video[0].into(),
                    SeqNo::from(track.seq),
                    (now_us * 9 / 100) as u32,
                    now,
                    i == last,
                    // str0m stops naming the media once a stream is acknowledged, on its resends
                    // too, so the server would never learn a layer's resend stream. Browsers
                    // name it until that stream is acknowledged.
                    ExtensionValues {
                        mid: Some(track.mid),
                        ..ExtensionValues::default()
                    },
                    true,
                    payload,
                );
            }
        }
    }

    /// One client takes what arrived and sends what it has.
    fn client(&mut self, who: usize) {
        let now = self.at();
        let measuring = self.measuring();
        let client = &mut self.clients[who];
        for (_, (to, data)) in client.down.deliver(self.now_us) {
            if to != client.public {
                continue;
            }
            client.heard_us = self.now_us;
            client.restarts = 0;
            // Keepalives are not anything a client's stack parses.
            if let Ok(receive) = Receive::new(
                Protocol::Udp,
                SERVER.parse().unwrap(),
                client.local,
                &data[..],
            ) {
                let _ = client.rtc.handle_input(Input::Receive(now, receive));
            }
        }
        // str0m also runs its timers on every receive, unless they have been run ahead.
        if who != LISTENER || !client.connected {
            client.rtc.handle_input(Input::Timeout(now)).unwrap();
        } else if self.now_us.is_multiple_of(LISTENER_TIMERS_US) {
            let next = now + Duration::from_micros(LISTENER_TIMERS_US);
            client.rtc.handle_input(Input::Timeout(next)).unwrap();
        }
        let mut taps = Vec::new();
        let mut transmits: Vec<Vec<u8>> = Vec::new();
        loop {
            match client.rtc.poll_output().unwrap() {
                Output::Timeout(_) => break,
                Output::Transmit(t) => transmits.push(t.contents.to_vec()),
                Output::Event(RtcEvent::Connected) => client.connected = true,
                Output::Event(RtcEvent::KeyframeRequest(request)) => {
                    if let Some(moved) = self.moved_us {
                        self.asked_us.get_or_insert(self.now_us - moved);
                    }
                    for track in &mut self.tracks {
                        if track.mid == request.mid && track.rid == request.rid {
                            track.encoder.keyframe_wanted = true;
                        }
                    }
                }
                Output::Event(RtcEvent::RawPacket(raw)) => match *raw {
                    RawPacket::RtpTx(header, bytes) => {
                        let tapped = Tapped::new(true, &header, &bytes);
                        if who == SPEAKER
                            && self.types.resend.contains(&tapped.pt)
                            && let Some(&[high, low]) = tapped.payload.get(..2)
                        {
                            let key = (tapped.ssrc, u16::from_be_bytes([high, low]));
                            if self
                                .resent
                                .get(&key)
                                .is_some_and(|at| self.now_us - at < PUBLISHER_ROUND_TRIP_US)
                            {
                                // Its datagram came out just before this report of it.
                                let ssrc = header.ssrc.to_be_bytes();
                                let held = transmits.pop_if(|d| d.get(8..12) == Some(&ssrc[..]));
                                assert!(held.is_some());
                                continue;
                            }
                            self.resent.insert(key, self.now_us);
                        }
                        taps.push(tapped);
                    }
                    RawPacket::RtcpRx(Rtcp::Nack(nack)) if who == SPEAKER && measuring => {
                        for entry in nack.reports.iter() {
                            let more = (0..16).filter(|i| entry.blp & (1 << i) != 0);
                            for seq in std::iter::once(0).chain(more.map(|i| i + 1)) {
                                let key = (*nack.ssrc, entry.pid.wrapping_add(seq));
                                self.asked.entry(key).or_default().push(self.now_us);
                            }
                        }
                    }
                    RawPacket::RtpRx(header, payload) => {
                        taps.push(Tapped::received(&header, &payload));
                    }
                    _ => {}
                },
                Output::Event(_) => {}
            }
        }
        let client = &mut self.clients[who];
        for data in transmits {
            client
                .up
                .send(self.now_us, data.len() + 28, (client.public, data));
        }
        for packet in taps {
            if packet.sent {
                if who == SPEAKER && self.bad == SPEAKER && self.measuring() {
                    self.ledger.sent(&self.types, &packet);
                }
            } else if who == LISTENER {
                self.listen(&packet);
            }
        }
    }

    fn measuring(&self) -> bool {
        (MEASURE_FROM_US..MEASURE_FROM_US + self.profile.duration_us).contains(&self.now_us)
    }

    /// The listener got one packet.
    fn listen(&mut self, packet: &Tapped) {
        if self.bad == LISTENER {
            self.ledger.arrived(&self.types, packet);
        }
        let now = self.now_us;
        let mut numbered = false;
        for (unit, _, kind) in self.types.units(packet) {
            if let Unit::Voice(n) = unit {
                self.heard.entry(n).or_insert(now);
                if let Some(restored) = self.restored_us
                    && u64::from(n) * 20_000 >= restored
                {
                    self.back_us.get_or_insert(now - restored);
                    self.restored_us = None;
                }
            }
            // Voice copies share their packet's number, as do frames sent together: the first
            // says which packet it is.
            if kind == score::Kind::Media
                && !std::mem::replace(&mut numbered, true)
                && *self
                    .numbers
                    .entry((packet.ssrc, packet.seq))
                    .or_insert(unit)
                    != unit
            {
                self.conflicts += 1;
            }
        }
        if packet.pt == protect::RED_PT || packet.pt == protect::RED_RTX_PT {
            return self.wrapped(packet);
        }
        let video = self.types.video.contains(&packet.pt);
        let data = match video {
            true => &packet.payload[..],
            false if self.types.resend.contains(&packet.pt) => {
                packet.payload.get(2..).unwrap_or_default()
            }
            false => return,
        };
        let Some(about) = media::about(data) else {
            return;
        };
        if video {
            self.unasked.insert(about.part);
        }
        // A resend travels on its own stream; keyframes are asked for on the main one.
        self.show(about, video.then_some(packet.ssrc));
    }

    fn show(&mut self, about: About, main_stream: Option<u32>) {
        let now = self.now_us;
        let decoded = self.viewer.receive(about, now);
        if let Some(ssrc) = main_stream {
            let stream = self.incoming.entry(ssrc).or_insert(Incoming {
                first_us: now,
                ..Incoming::default()
            });
            stream.source = about.part.source;
            stream.last_us = now;
        }
        if decoded {
            let source = about.part.source;
            for stream in self.incoming.values_mut().filter(|s| s.source == source) {
                stream.decoded_us = Some(now);
            }
        }
    }

    /// Video in its wrapper, media or parity, the way a browser takes it.
    fn wrapped(&mut self, packet: &Tapped) {
        // Only parity is ever sent on the resend stream: a resent covered packet could not be
        // told from the original by any test here, but would spoil parity in a browser.
        let resent = packet.pt == protect::RED_RTX_PT;
        let data = &packet.payload[if resent {
            2.min(packet.payload.len())
        } else {
            0
        }..];
        let Some((&inner, data)) = data.split_first() else {
            return;
        };
        let parity = inner & 0x7f == protect::PARITY_PT;
        let asked =
            parity && !resent && self.room.repaired(&name(LISTENER), packet.ssrc, packet.seq);
        let ssrc = if resent {
            let first = u16::from_be_bytes([packet.payload[0], packet.payload[1]]);
            let found = self
                .parity
                .iter()
                .rev()
                .find(|p| p.0 == first && p.2.get(1..).is_some_and(|d| d == data));
            match found {
                Some(found) => found.1,
                None => return,
            }
        } else {
            packet.ssrc
        };
        let receiver = self
            .recovery
            .entry(ssrc)
            .or_insert_with(|| Receiver::new(ssrc));
        let rebuilt = if parity {
            receiver.parity(data)
        } else {
            self.conflicts += usize::from(resent);
            let Some(wire) = self.wire.get(&(ssrc, packet.seq)) else {
                return;
            };
            receiver.media(wire.clone())
        };
        if !parity && let Some(about) = media::about(data) {
            self.unasked.insert(about.part);
            self.show(about, Some(ssrc));
        }
        for rebuilt_packet in rebuilt {
            let seq = u16::from_be_bytes([rebuilt_packet[2], rebuilt_packet[3]]);
            if self.wire.get(&(ssrc, seq)) != Some(&rebuilt_packet) {
                self.conflicts += 1;
                continue;
            }
            self.rebuilt += 1;
            self.room.rebuilt(&name(LISTENER), ssrc, seq);
            let data = recover::payload(&rebuilt_packet);
            if let Some(about) = media::about(data) {
                if !asked {
                    self.unasked.insert(about.part);
                }
                self.show(about, Some(ssrc));
            }
        }
    }

    fn server(&mut self) {
        let now = self.at();
        let mut out = Out::default();
        for (who, client) in self.clients.iter_mut().enumerate() {
            for (_, (source, data)) in client.up.deliver(self.now_us) {
                // A packet the room cannot take is dropped, as the server does.
                let _ = self.room.receive(
                    &name(who),
                    Protocol::Udp,
                    source,
                    SERVER.parse().unwrap(),
                    &data,
                    now,
                    &mut out,
                );
            }
        }
        if self.now_us.is_multiple_of(TICK_US) {
            self.room.tick(now, &mut out);
        }
        let measuring = self.measuring();
        for who in 0..self.clients.len() {
            let taps = self.room.tap(&name(who));
            for packet in taps {
                if who != self.bad {
                    continue;
                }
                if who == LISTENER && packet.sent {
                    self.keep(&packet);
                }
                if who == LISTENER && packet.sent {
                    let probe = self.room.probed(&name(who), packet.ssrc, packet.seq);
                    let bytes = packet.raw.len() as u64 + 40;
                    let data = match packet.pt == protect::RED_PT {
                        true => packet.payload.get(1..),
                        false => Some(&packet.payload[..]),
                    };
                    let about = data.and_then(media::about);
                    let slot = self.diag.entry(self.now_us / 250_000).or_default();
                    match about {
                        _ if probe => slot[4] += bytes,
                        Some(a) if a.needs.is_none() => slot[2 + usize::from(a.part.source != CAMERA)] += bytes,
                        Some(a) => slot[usize::from(a.part.source != CAMERA)] += bytes,
                        None => slot[5] += bytes,
                    }
                    slot[6] = self.room.estimate(&name(who)) / 1000;
                }
                match (who, packet.sent) {
                    (LISTENER, true) if measuring => {
                        let probe = self.room.probed(&name(who), packet.ssrc, packet.seq);
                        match probe && self.types.parity(&packet) > 0 {
                            true => self.ledger.probe(&self.types, &packet),
                            false => self.ledger.sent(&self.types, &packet),
                        }
                    }
                    (SPEAKER, false) => self.ledger.arrived(&self.types, &packet),
                    _ => {}
                }
            }
        }
        for datagram in out.datagrams {
            for client in &mut self.clients {
                if client.public == datagram.destination {
                    let bytes = datagram.payload.len() + 28;
                    client
                        .down
                        .send(self.now_us, bytes, (datagram.destination, datagram.payload));
                    break;
                }
            }
        }
        for event in out.events {
            if let Event::SubscriptionOffer { peer, sdp, .. } = event {
                self.answer(&peer, &sdp);
            }
        }
    }

    /// Note one packet the server sends the listener, for what is later made of it.
    fn keep(&mut self, packet: &Tapped) {
        let data = if packet.pt == protect::RED_PT {
            let inner = packet.payload.first().map_or(0, |pt| pt & 0x7f);
            if inner != protect::PARITY_PT {
                let header = packet.raw.len() - packet.payload.len() - packet.padding;
                let received = protect::unwrap(&packet.raw, header, &self.mutable);
                self.wire.insert((packet.ssrc, packet.seq), received);
            }
            if inner == protect::PARITY_PT {
                self.parity
                    .push((packet.seq, packet.ssrc, packet.payload.clone()));
            }
            packet.payload.get(1..)
        } else if self.types.video.contains(&packet.pt) {
            // Sent as it is, and padding parity may cover it: kept as the wrapped ones are.
            let header = packet.raw.len() - packet.payload.len() - packet.padding;
            let mut wrapped = packet.raw.clone();
            wrapped.insert(header, packet.pt);
            let received = protect::unwrap(&wrapped, header, &self.mutable);
            self.wire.insert((packet.ssrc, packet.seq), received);
            Some(&packet.payload[..])
        } else {
            None
        };
        if let Some(about) = data.and_then(media::about)
            && about.tid == 0
            && self.measuring()
        {
            self.base.insert((about.part, about.count));
        }
    }

    /// Signalling is not what is under test: offers are answered at once.
    fn answer(&mut self, peer: &str, sdp: &str) {
        let who = (0..self.clients.len())
            .find(|&who| name(who) == peer)
            .unwrap();
        // Without the plain "nack" feedback the listener asks for nothing again.
        let sdp: String = sdp
            .split_inclusive('\n')
            .filter(|line| {
                let asks = line.starts_with("a=rtcp-fb:") && line.trim_end().ends_with(" nack");
                !(self.no_resends && asks)
            })
            .collect();
        let offer = SdpOffer::from_sdp_string(&sdp).unwrap();
        let answer = self.clients[who].rtc.sdp_api().accept_offer(offer).unwrap();
        let now = self.at();
        let mut answer = add_red(&answer.to_sdp_string());
        if sdp.contains("ulpfec") {
            answer = protect::add_parity(&answer, "a=recvonly");
        }
        if who == LISTENER {
            self.mutable = protect::mutable_ids(&answer);
        }
        self.room.accept_answer(peer, &answer, now).unwrap();
    }

    /// Every 100 ms: each client looks at its path, and the estimate is sampled.
    fn watch(&mut self, end: u64) {
        let now = self.now_us;
        for client in &mut self.clients {
            if !client.connected {
                continue;
            }
            let quiet = now - client.heard_us;
            if quiet < 100_000 && client.gave_up.take() == Some(client.public) {
                client.patient_until_us = now + PATIENT_FOR_US;
            }
            let mut enough = SILENT_US;
            let mut gap = GAPS_US[client.restarts.min(GAPS_US.len() - 1)];
            if now < client.patient_until_us {
                enough = PATIENT_SILENT_US;
                gap = gap.max(PATIENT_SILENT_US);
            }
            if quiet >= enough && now - client.restarted_us >= gap {
                client.restarts += 1;
                client.restarted_us = now;
                client.gave_up = Some(client.public);
                client.restart();
            }
        }
        if now >= MEASURE_FROM_US && now < end {
            let estimate = self.room.estimate(&name(LISTENER)) as f64;
            self.estimate = (self.estimate.0 + estimate, self.estimate.1 + 1);
            if let Some(rate) = self.clients[LISTENER].down.link.config.rate_bps {
                self.ratio = (self.ratio.0 + estimate / rate as f64, self.ratio.1 + 1);
            }
        }
        let stuck: Vec<u32> = self
            .incoming
            .iter()
            .filter(|(_, s)| {
                now - s.last_us < 500_000
                    && now - s.decoded_us.unwrap_or(s.first_us) > STUCK_US
                    && now - s.asked_us > 1_000_000
            })
            .map(|(ssrc, _)| *ssrc)
            .collect();
        for ssrc in stuck {
            let mut api = self.clients[LISTENER].rtc.direct_api();
            if let Some(stream) = api.stream_rx(&Ssrc::from(ssrc)) {
                stream.request_keyframe(KeyframeRequestKind::Pli);
                self.incoming.entry(ssrc).or_default().asked_us = now;
            }
        }
    }

    fn large_again_ms(&self, end: u64) -> Option<u64> {
        let from = self.last_step_us?;
        let large = |source: u8, least: usize, at: u64| {
            let frames = self
                .viewer
                .shown
                .iter()
                .filter(|f| f.1 == source && (at..at + 1_000_000).contains(&f.0));
            frames.clone().count() >= least && frames.clone().all(|f| f.2 == 2)
        };
        // The camera has 24 frames a second when large, the screen 10.
        (from..end.saturating_sub(1_000_000))
            .step_by(100_000)
            .find(|&at| large(CAMERA, 20, at) && large(SCREEN, 8, at))
            .map(|at| (at - from) / 1_000)
    }

    fn score(self, end: u64) -> Score {
        let spoken: Vec<(u32, u64)> = self
            .spoken
            .iter()
            .copied()
            .filter(|(_, at)| (MEASURE_FROM_US..end).contains(at))
            .collect();
        let of = |mic: usize| {
            let theirs: Vec<(u32, u64)> = spoken
                .iter()
                .copied()
                .filter(|(n, _)| (n >> 24) as usize == mic)
                .collect();
            score::voice(&theirs, &self.heard, self.playout_us)
        };
        let (heard_pct, silence_ms, p95_ms) = of(0);
        if std::env::var("DIAG").is_ok() {
            let mut late: std::collections::BTreeMap<u64, (u64, u64, u64)> = Default::default();
            for &(n, at) in self.spoken.iter().filter(|(n, at)| n >> 24 == 0 && *at < end) {
                let slot = late.entry(at / 250_000).or_default();
                match self.heard.get(&n) {
                    Some(a) => {
                        let d = a.saturating_sub(at) / 1000;
                        slot.0 = slot.0.max(d);
                        slot.1 += u64::from(d > 190);
                    }
                    None => slot.2 += 1,
                }
            }
            println!("D p95 {p95_ms} silence {silence_ms} from {}", MEASURE_FROM_US / 250_000);
            for (slot, (max, over, lost)) in late {
                let b = self.diag.get(&slot).copied().unwrap_or_default();
                println!("D {slot} delay {max} over {over} lost {lost} cam {} scr {} camkey {} scrkey {} probe {} other {} est {}", b[0], b[1], b[2], b[3], b[4], b[5], b[6]);
            }
        }
        let soon: Vec<(u32, u64)> = spoken
            .iter()
            .copied()
            .filter(|(n, _)| n >> 24 == 0)
            .collect();
        let soon_pct = score::within(&soon, &self.heard, 300_000);
        let others = (1..self.mics.len())
            .filter(|&mic| self.mics[mic].talks)
            .map(of)
            .collect();
        let (resent_pct, redundant_pct, needless_pct) = self.ledger.overhead();
        // How often the server asked, and how often again before an answer could have come.
        let times: Vec<&Vec<u64>> = self.asked.values().collect();
        let requests: usize = times.iter().map(|t| t.len()).sum();
        let early: usize = times
            .iter()
            .map(|t| {
                t.windows(2)
                    .filter(|w| w[1] - w[0] < PUBLISHER_ROUND_TRIP_US)
                    .count()
            })
            .sum();
        let published = !self.tracks.is_empty();
        let listener = self.bad == LISTENER;
        let video = |source| {
            published.then(|| Video::new(&self.viewer.shown, source, MEASURE_FROM_US, end))
        };
        // A frame of the base layer waited if any of its packets had to be asked for.
        let mut frames: HashMap<(u8, u8, u32), bool> = HashMap::new();
        for &(part, count) in &self.base {
            frames
                .entry((part.source, part.rank, part.frame))
                .or_insert_with(|| {
                    (0..count).any(|index| !self.unasked.contains(&Part { index, ..part }))
                });
        }
        let base_wait_pct = listener.then(|| {
            100.0 * frames.values().filter(|w| **w).count() as f64 / frames.len().max(1) as f64
        });
        let cam_delay_ms = listener.then(|| {
            let mut delays: Vec<u64> = self
                .viewer
                .delays
                .iter()
                .filter(|d| d.1 == CAMERA && (MEASURE_FROM_US..end).contains(&d.0))
                .map(|d| d.2)
                .collect();
            delays.sort_unstable();
            delays
                .get(delays.len() * 95 / 100)
                .map_or(0, |us| us / 1_000)
        });
        let arrived = (1..self.mics.len())
            .map(|mic| {
                self.heard
                    .keys()
                    .filter(|n| (*n >> 24) as usize == mic)
                    .count()
            })
            .collect();
        Score {
            arrived,
            rebuilt: self.rebuilt,
            parity_pct: self.ledger.parity_pct(),
            probe_pct: self.ledger.probe_pct(),
            base_wait_pct,
            cam_delay_ms,
            heard_pct,
            soon_pct,
            silence_ms,
            p95_ms,
            camera: video(CAMERA),
            screen: video(SCREEN),
            estimate_kbps: listener
                .then(|| self.estimate.0 / f64::from(self.estimate.1.max(1)) / 1_000.0),
            estimate_ratio: (listener && self.ratio.1 > 0)
                .then(|| self.ratio.0 / f64::from(self.ratio.1)),
            resent_pct,
            redundant_pct,
            needless_pct,
            back_ms: self.back_us.map(|us| us / 1_000),
            large_again_ms: self.large_again_ms(end),
            asked_ms: self.asked_us.map(|us| us / 1_000),
            conflicts: self.conflicts,
            others,
            requests_per_s: requests as f64 / (self.profile.duration_us as f64 / 1e6),
            requests_early_pct: 100.0 * early as f64 / requests.max(1) as f64,
        }
    }
}
