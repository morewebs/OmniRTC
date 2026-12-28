//! A room driven by real str0m clients over an in-memory network: no sockets, no clock.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer};
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Extension, ExtensionValues, SeqNo, Ssrc};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc, RtcConfig};

use omnirtc_core::red;
use omnirtc_sim::Rng;

use crate::peer::{RED_PT, add_red};
use crate::room::Out;
use crate::{Event, Permissions, Room};

const SERVER: &str = "192.0.2.1:4000";
const STEP: Duration = Duration::from_millis(5);

struct Client {
    name: &'static str,
    rtc: Rtc,
    /// Where its datagrams appear to come from; changing it is moving to another network.
    addr: SocketAddr,
    connected: bool,
    heard: Vec<u64>,
    /// The audio payloads behind `heard`.
    payloads: Vec<Vec<u8>>,
    /// What it sends as a frame.
    frame: Vec<u8>,
    /// Its answers say that it plays voice without the voice channel.
    declares_plain: bool,
    /// The stream it last heard.
    ssrc: Option<Ssrc>,
    /// The last RTP packet it received.
    last_heard: Option<str0m::rtp::RtpPacket>,
    /// The last RTP packet it put on the network, as it left.
    last_rtp: Vec<u8>,
    /// How often it was asked for a keyframe.
    keyframe_requests: usize,
}

impl Client {
    fn drain(&mut self, out: &mut Vec<(SocketAddr, Vec<u8>)>) {
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(_) => return,
                Output::Transmit(t) => {
                    let data = t.contents.to_vec();
                    if data[0] >> 6 == 2 && !(192..224).contains(&data[1]) {
                        self.last_rtp = data.clone();
                    }
                    out.push((self.addr, data));
                }
                Output::Event(RtcEvent::Connected) => self.connected = true,
                Output::Event(RtcEvent::KeyframeRequest(_)) => self.keyframe_requests += 1,
                Output::Event(RtcEvent::RtpPacket(packet)) => {
                    self.ssrc = Some(packet.header.ssrc);
                    self.heard.push(*packet.seq_no);
                    self.payloads.push(packet.payload.clone());
                    self.last_heard = Some(packet);
                }
                Output::Event(_) => {}
            }
        }
    }
}

struct Net {
    room: Room,
    clients: Vec<Client>,
    now: Instant,
    offers: Vec<(String, String)>,
    /// Lose every such datagram on the way to a client; 0 loses none.
    lose_every: usize,
    sent_down: usize,
    /// Nothing passes to or from this client, which is how a network that is gone looks.
    cut: Option<&'static str>,
    /// Whoever joins next names AV1 first on its video, as our client does on its screen.
    av1_first: bool,
    /// When set, damaged copies and random datagrams are delivered besides the real ones.
    noise: Option<Rng>,
}

impl Net {
    fn new() -> Self {
        Net {
            room: Room::new(SERVER.parse().unwrap(), None, true),
            clients: Vec::new(),
            now: Instant::now(),
            offers: Vec::new(),
            lose_every: 0,
            sent_down: 0,
            noise: None,
            cut: None,
            av1_first: false,
        }
    }

    /// Join, offering one audio track.
    fn join(&mut self, name: &'static str) -> Mid {
        self.join_with(name, &[MediaKind::Audio])[0]
    }

    fn join_with(&mut self, name: &'static str, kinds: &[MediaKind]) -> Vec<Mid> {
        self.join_as(name, kinds, |config| config)
    }

    /// `codecs` narrows what the client takes and offers to send.
    fn join_as(
        &mut self,
        name: &'static str,
        kinds: &[MediaKind],
        codecs: fn(RtcConfig) -> RtcConfig,
    ) -> Vec<Mid> {
        let addr: SocketAddr = format!("198.51.100.{}:5000", self.clients.len() + 1)
            .parse()
            .unwrap();
        let mut config = codecs(Rtc::builder().set_rtp_mode(true));
        // Redundant audio, as a browser takes it.
        config.codec_config().add_config(
            RED_PT.into(),
            None,
            Codec::Unknown,
            Frequency::FORTY_EIGHT_KHZ,
            Some(2),
            Default::default(),
        );
        let mut rtc = config.build(self.now);
        rtc.add_local_candidate(Candidate::host(addr, Protocol::Udp).unwrap());
        self.room
            .add_peer(name, Permissions::all(), false, self.now)
            .unwrap();
        let mut api = rtc.sdp_api();
        let mids: Vec<Mid> = kinds
            .iter()
            .map(|&kind| api.add_media(kind, Direction::SendOnly, None, None, None))
            .collect();
        let (offer, pending) = api.apply().unwrap();
        let mut offer = add_red(&offer.to_sdp_string());
        if self.av1_first {
            let video = offer
                .lines()
                .filter_map(|l| l.strip_prefix("a=mid:"))
                .map(Mid::from)
                .collect();
            offer = crate::screen::choose(&offer, &video, true);
            // The mark comes before the offer, from a client.
            self.room.mark_screen_share_mid(name, &mids[0].to_string());
        }
        let answer = self.room.accept_offer(name, &offer).unwrap();
        rtc.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap())
            .unwrap();
        self.clients.push(Client {
            name,
            rtc,
            addr,
            connected: false,
            heard: Vec::new(),
            payloads: Vec::new(),
            frame: vec![1; 40],
            declares_plain: false,
            ssrc: None,
            last_heard: None,
            last_rtp: Vec::new(),
            keyframe_requests: 0,
        });
        mids
    }

    fn client(&mut self, name: &str) -> &mut Client {
        self.clients.iter_mut().find(|c| c.name == name).unwrap()
    }

    /// Run both ends for a while, delivering every datagram at once.
    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        while self.now < end {
            self.now += STEP;
            let mut up = Vec::new();
            for client in &mut self.clients {
                client.rtc.handle_input(Input::Timeout(self.now)).unwrap();
                client.drain(&mut up);
            }
            let mut out = Out::default();
            self.room.tick(self.now, &mut out);
            for (source, data) in up {
                let name = self.clients.iter().find(|c| c.addr == source).unwrap().name;
                if self.cut == Some(name) {
                    continue;
                }
                self.disturb(name, source, &data, &mut out);
                self.room
                    .receive(
                        name,
                        Protocol::Udp,
                        source,
                        SERVER.parse().unwrap(),
                        &data,
                        self.now,
                        &mut out,
                    )
                    .unwrap();
            }
            for datagram in out.datagrams {
                self.sent_down += 1;
                if self.lose_every > 0 && self.sent_down.is_multiple_of(self.lose_every) {
                    continue;
                }
                let Some(client) = self
                    .clients
                    .iter_mut()
                    .find(|c| c.addr == datagram.destination && self.cut != Some(c.name))
                else {
                    continue;
                };
                let receive = Receive::new(
                    datagram.protocol,
                    datagram.source,
                    datagram.destination,
                    &datagram.payload[..],
                );
                // Keepalives are not anything a client's stack parses.
                if let Ok(receive) = receive {
                    client
                        .rtc
                        .handle_input(Input::Receive(self.now, receive))
                        .unwrap();
                }
            }
            for event in out.events {
                if let Event::SubscriptionOffer { peer, sdp, .. } = event {
                    self.offers.push((peer, sdp));
                }
            }
        }
    }

    /// Run until the server sends to where the client now is.
    fn follow(&mut self, name: &str) {
        let addr = self.client(name).addr;
        for _ in 0..100 {
            if self.room.address(name) == Some(addr) {
                return;
            }
            self.run(Duration::from_millis(100));
        }
        panic!("the server never followed");
    }

    fn answer_offers(&mut self) {
        for (name, sdp) in std::mem::take(&mut self.offers) {
            let offer = SdpOffer::from_sdp_string(&sdp).unwrap();
            let answer = self
                .client(&name)
                .rtc
                .sdp_api()
                .accept_offer(offer)
                .unwrap();
            // str0m does not know the codec's name, which a browser's answer does.
            let mut answer = answer
                .to_sdp_string()
                .replace("a=mid:", "a=rtpmap:63 red/48000/2\r\na=mid:");
            // The line the browser client adds (connection/media.js).
            if self.client(&name).declares_plain {
                answer.push_str("a=x-omnirtc-plain-voice\r\n");
            }
            self.room.accept_answer(&name, &answer, self.now).unwrap();
        }
    }

    fn speak(&mut self, name: &str, mid: Mid, from: u64, count: u64) {
        for seq in from..from + count {
            let now = self.now;
            let client = self.client(name);
            let frame = client.frame.clone();
            let pt = client
                .rtc
                .codec_config()
                .params()
                .iter()
                .find(|p| p.spec().codec.is_audio())
                .unwrap()
                .pt();
            let mut api = client.rtc.direct_api();
            let stream = api.stream_tx_by_mid(mid, None).unwrap();
            let _: Ssrc = stream.ssrc();
            stream
                .write_rtp(
                    pt,
                    SeqNo::from(seq),
                    seq as u32 * 960,
                    now,
                    false,
                    ExtensionValues::default(),
                    false,
                    frame,
                )
                .unwrap();
            self.run(Duration::from_millis(20));
        }
    }
}

impl Net {
    /// Send VP8 frames of one packet each, 20 ms apart; every 100th number is a keyframe.
    fn film(&mut self, name: &str, mid: Mid, from: u64, count: u64) {
        for seq in from..from + count {
            let now = self.now;
            let client = self.client(name);
            let pt = client
                .rtc
                .codec_config()
                .params()
                .iter()
                .find(|p| p.spec().codec == str0m::format::Codec::Vp8)
                .unwrap()
                .pt();
            let mut api = client.rtc.direct_api();
            let stream = api.stream_tx_by_mid(mid, None).unwrap();
            let mut payload = vec![0; 200];
            payload[0] = 0x10;
            payload[1] = u8::from(seq % 100 != 0);
            stream
                .write_rtp(
                    pt,
                    SeqNo::from(seq),
                    seq as u32 * 1800,
                    now,
                    true,
                    ExtensionValues::default(),
                    false,
                    payload,
                )
                .unwrap();
            self.run(Duration::from_millis(20));
        }
    }

    /// `a` films, `b` watches, and everything has settled.
    fn filming() -> (Net, Mid) {
        let mut net = Net::new();
        let mid = net.join_with("a", &[MediaKind::Video])[0];
        net.join("b");
        net.run(Duration::from_secs(1));
        net.film("a", mid, 100, 5);
        net.room.subscribe("b").unwrap();
        net.run(Duration::from_millis(200));
        net.answer_offers();
        net.run(Duration::from_millis(200));
        net.film("a", mid, 200, 150);
        (net, mid)
    }

    /// Keyframes asked of `a` in the second after `who` was unreachable for `gone`.
    fn requests_after_a_hole(who: &'static str, gone: Duration) -> usize {
        let (mut net, mid) = Net::filming();
        net.cut = Some(who);
        net.film("a", mid, 401, gone.as_millis() as u64 / 20);
        let before = net.client("a").keyframe_requests;
        net.cut = None;
        // Numbers without keyframes, so that only the server can ask for one.
        net.film("a", mid, 601, 50);
        net.client("a").keyframe_requests - before
    }
}

#[test]
fn nothing_is_asked_of_a_publisher_while_the_link_is_whole() {
    let (mut net, mid) = Net::filming();
    let before = net.client("a").keyframe_requests;
    net.film("a", mid, 401, 99);
    assert_eq!(net.client("a").keyframe_requests, before);
}

#[test]
fn a_listener_back_from_a_long_silence_gets_a_new_keyframe_asked_for() {
    // What was sent meanwhile is too old to resend, and the browser would ask for it for a
    // second before giving up.
    assert!(Net::requests_after_a_hole("b", Duration::from_secs(3)) > 0);
    assert_eq!(Net::requests_after_a_hole("b", Duration::from_secs(1)), 0);
}

#[test]
fn a_publisher_whose_video_returns_late_is_still_asked_for_a_keyframe() {
    // What comes back first is a connectivity check or a report: there is no video yet to
    // ask for, and the request must not be spent on that.
    let (mut net, mid) = Net::filming();
    net.cut = Some("a");
    net.film("a", mid, 401, 250);
    let before = net.client("a").keyframe_requests;
    net.cut = None;
    net.run(Duration::from_secs(2));
    net.film("a", mid, 701, 50);
    assert!(net.client("a").keyframe_requests > before);
}

#[test]
fn a_publisher_back_from_a_long_silence_is_asked_for_a_keyframe() {
    assert!(Net::requests_after_a_hole("a", Duration::from_secs(3)) > 0);
}

#[test]
fn a_publisher_on_another_network_is_asked_for_a_keyframe() {
    let (mut net, mid) = Net::filming();
    let before = net.client("a").keyframe_requests;
    net.client("a").addr = "203.0.113.1:6000".parse().unwrap();
    // The next check comes from the new address; only numbers without keyframes meanwhile.
    for from in [401, 501, 601] {
        net.film("a", mid, from, 90);
    }
    assert!(net.client("a").keyframe_requests > before);
}

#[test]
fn the_server_does_not_tell_the_browser_to_wait_with_nominating() {
    // Chrome nominates a path with its first check unless the other side calls itself
    // ice-lite, and no DTLS answer can leave before a path is nominated.
    let mut net = Net::new();
    net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    assert!(!net.offers.is_empty());
    for (_, sdp) in &net.offers {
        assert!(!sdp.contains("a=ice-lite"), "{sdp}");
    }
    let mut rtc = Rtc::builder().build(net.now);
    let mut api = rtc.sdp_api();
    api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
    let (offer, _pending) = api.apply().unwrap();
    net.room
        .add_peer("c", Permissions::all(), false, net.now)
        .unwrap();
    let answer = net.room.accept_offer("c", &offer.to_sdp_string()).unwrap();
    assert!(!answer.contains("a=ice-lite"), "{answer}");
}

#[test]
fn voice_reaches_a_listener_and_survives_a_move_to_another_address() {
    let mut net = Net::new();
    let mid = net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    assert!(net.clients.iter().all(|c| c.connected));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.speak("a", mid, 100, 20);
    let heard = net.client("b").heard.len();
    assert!(heard >= 18, "{heard}");

    // The talker changes network: media arrives from a new address after the next check.
    net.client("a").addr = "203.0.113.1:6000".parse().unwrap();
    net.run(Duration::from_secs(6));
    net.client("b").heard.clear();
    net.speak("a", mid, 120, 20);
    let heard = net.client("b").heard.len();
    assert!(heard >= 18, "{heard}");
}

#[test]
fn a_new_port_at_the_same_address_keeps_what_was_learned_about_the_link() {
    let mut net = Net::new();
    let mid = net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.lose_every = 3;
    net.speak("a", mid, 100, 100);
    net.lose_every = 0;
    assert!(net.room.loss("b") > 0.05, "{}", net.room.loss("b"));

    // A router rebinds, or a restart gathers on the network it was already on.
    net.client("b").addr.set_port(6000);
    net.follow("b");
    assert!(net.room.loss("b") > 0.05, "{}", net.room.loss("b"));

    // Another network is another route.
    net.client("b").addr = "203.0.113.1:6000".parse().unwrap();
    net.follow("b");
    assert_eq!(net.room.loss("b"), 0.0);
}

#[test]
fn a_peer_that_may_not_have_its_answer_joins_anew() {
    let mut net = Net::new();
    net.join("a");
    let ufrag = net
        .client("a")
        .rtc
        .direct_api()
        .local_ice_credentials()
        .ufrag;
    // Answered, but nothing has come from it since: the answer may be lost.
    assert!(net.room.resume("a", &ufrag).is_none());
    net.run(Duration::from_secs(1));
    assert!(net.room.resume("a", &ufrag).is_some());
}

#[test]
fn media_is_kept_only_for_the_connection_it_belongs_to() {
    let mut net = Net::new();
    net.join("a");
    net.run(Duration::from_secs(1));
    let ufrag = net
        .client("a")
        .rtc
        .direct_api()
        .local_ice_credentials()
        .ufrag;
    assert!(net.room.resume("a", &ufrag).is_some());
    assert!(net.room.resume("a", "another-device").is_none());
    assert!(net.room.resume("b", &ufrag).is_none());
}

fn below(rng: &mut Rng, n: usize) -> usize {
    (rng.unit() * n as f64) as usize
}

/// Flip, cut, extend or replace some of `data`.
fn damage(rng: &mut Rng, data: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    match below(rng, 4) {
        0 => data.truncate(below(rng, data.len() + 1)),
        1 => data.extend((0..below(rng, 40)).map(|_| below(rng, 256) as u8)),
        2 => {
            data = (0..below(rng, 100))
                .map(|_| below(rng, 256) as u8)
                .collect()
        }
        _ => {}
    }
    for _ in 0..=below(rng, 4) {
        if !data.is_empty() {
            let at = below(rng, data.len());
            data[at] ^= 1 << below(rng, 8);
        }
    }
    data
}

impl Net {
    fn disturb(&mut self, name: &str, source: SocketAddr, data: &[u8], out: &mut Out) {
        let Some(rng) = &mut self.noise else { return };
        if below(rng, 4) != 0 {
            return;
        }
        let data = damage(rng, data);
        // Refusing is fine; panicking is not.
        let _ = self.room.receive(
            name,
            Protocol::Udp,
            source,
            SERVER.parse().unwrap(),
            &data,
            self.now,
            out,
        );
    }

    /// One packet of nonsense under a payload type the server takes.
    fn nonsense(&mut self, name: &str, mid: Mid, pt: u8, seq: u64, rng: &mut Rng) {
        let now = self.now;
        let payload: Vec<u8> = (0..1 + below(rng, 60))
            .map(|_| match below(rng, 4) {
                0 => 0,
                1 => 0x80 | below(rng, 128) as u8,
                _ => below(rng, 256) as u8,
            })
            .collect();
        let ext = ExtensionValues {
            audio_level: Some(below(rng, 256) as u8 as i8),
            voice_activity: Some(below(rng, 2) == 0),
            ..ExtensionValues::default()
        };
        let timestamp = match below(rng, 3) {
            0 => below(rng, 1 << 32) as u32,
            _ => seq as u32 * 960,
        };
        let marker = below(rng, 2) == 0;
        let mut api = self.client(name).rtc.direct_api();
        let stream = api.stream_tx_by_mid(mid, None).unwrap();
        stream
            .write_rtp(
                pt.into(),
                SeqNo::from(seq),
                timestamp,
                now,
                marker,
                ext,
                false,
                payload,
            )
            .unwrap();
    }
}

#[test]
fn a_packet_too_short_to_decrypt_costs_only_itself() {
    let mut net = Net::new();
    let mid = net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.speak("a", mid, 100, 5);

    // Cut off right after the header, under a new number, and the shortest of control packets:
    // anyone in the room can send either.
    let mut rtp = net.client("a").last_rtp.clone();
    let extensions = usize::from(u16::from_be_bytes([rtp[14], rtp[15]])) * 4;
    rtp.truncate(12 + 4 + extensions + 5);
    rtp[3] = rtp[3].wrapping_add(1);
    let mut rtcp = vec![0x80, 200, 0, 1];
    rtcp.resize(20, 0);
    let source = net.client("a").addr;
    for data in [rtp, rtcp] {
        let result = net.room.receive(
            "a",
            Protocol::Udp,
            source,
            SERVER.parse().unwrap(),
            &data,
            net.now,
            &mut Out::default(),
        );
        assert!(result.is_err());
    }

    net.client("b").heard.clear();
    net.speak("a", mid, 105, 20);
    let heard = net.client("b").heard.len();
    assert!(heard >= 18, "{heard}");
}

#[test]
fn nonsense_from_the_network_leaves_the_room_working() {
    for seed in [1, 2, 3] {
        let mut rng = Rng::new(seed);
        let mut net = Net::new();
        let kinds = [MediaKind::Audio, MediaKind::Video];
        let mids = net.join_with("a", &kinds);
        net.join_with("b", &kinds);
        net.run(Duration::from_secs(1));
        net.room.subscribe("b").unwrap();
        net.run(Duration::from_millis(200));
        net.answer_offers();
        net.run(Duration::from_millis(200));

        // Every payload type the sender negotiated, and redundant audio.
        let pts: Vec<(bool, u8)> = net
            .client("a")
            .rtc
            .codec_config()
            .params()
            .iter()
            .map(|p| (p.spec().codec.is_audio(), *p.pt()))
            .chain([(true, RED_PT)])
            .collect();
        net.noise = Some(Rng::new(seed + 100));
        let mut seqs = [1_000u64; 2];
        for _ in 0..600 {
            let (audio, pt) = pts[below(&mut rng, pts.len())];
            let track = usize::from(!audio);
            seqs[track] += match below(&mut rng, 20) {
                0 => below(&mut rng, 3_000) as u64,
                1 => 0,
                _ => 1,
            };
            let seq = seqs[track] - below(&mut rng, 3) as u64;
            net.nonsense("a", mids[track], pt, seq, &mut rng);
            net.run(STEP);
        }
        net.run(Duration::from_secs(1));
        assert!(net.client("b").heard.len() > 100);

        net.noise = None;
        net.client("b").heard.clear();
        net.speak("a", mids[0], seqs[0] + 1, 20);
        let heard = net.client("b").heard.len();
        assert!(heard >= 18, "seed {seed}: {heard}");
    }
}

#[test]
fn damaged_descriptions_and_candidates_are_refused_not_fatal() {
    let now = Instant::now();
    let mut rtc = Rtc::builder().set_rtp_mode(true).build(now);
    let addr = "198.51.100.1:5000".parse().unwrap();
    rtc.add_local_candidate(Candidate::host(addr, Protocol::Udp).unwrap());
    let mut api = rtc.sdp_api();
    api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
    api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
    let offer = api.apply().unwrap().0.to_sdp_string();
    let candidate = "candidate:1 1 udp 2130706431 198.51.100.1 5000 typ host";

    let mut rng = Rng::new(7);
    let mut garble = |text: &str| {
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        for _ in 0..=below(&mut rng, 3) {
            let at = below(&mut rng, lines.len());
            match below(&mut rng, 4) {
                0 => drop(lines.remove(at)),
                1 => lines.insert(at, lines[below(&mut rng, lines.len())].clone()),
                2 => {
                    lines[at] =
                        String::from_utf8_lossy(&damage(&mut rng, lines[at].as_bytes())).into()
                }
                _ => {
                    let words: Vec<&str> = lines[at].split(' ').collect();
                    let keep = below(&mut rng, words.len());
                    lines[at] = words[..keep].join(" ");
                }
            }
            if lines.is_empty() {
                break;
            }
        }
        lines.join("\r\n") + "\r\n"
    };
    let mut room = Room::new(SERVER.parse().unwrap(), None, true);
    for n in 0..600 {
        room.add_peer("a", Permissions::all(), false, now).unwrap();
        let _ = room.accept_offer("a", &garble(&offer));
        let _ = room.add_ice_candidate("a", &garble(candidate));
        let _ = room.accept_offer("a", &offer);
        let _ = room.add_ice_candidate("a", &garble(candidate));
        let _ = room.accept_answer("a", &garble(&offer), now);
        room.mark_screen_share_mid("a", &garble(&offer));
        if n % 50 == 0 {
            room.tick(now + Duration::from_secs(n), &mut Out::default());
        }
    }
}

/// A STUN message naming the server's user, then whatever attributes `rng` picks: any length,
/// the last one often with nothing behind it.
fn crafted_stun(rng: &mut Rng) -> Vec<u8> {
    const KINDS: [u16; 12] = [
        0x0006, 0x0008, 0x0009, 0x000c, 0x000d, 0x0012, 0x0016, 0x0020, 0x0024, 0x0025, 0x8028,
        0xc057,
    ];
    let mut body = vec![0, 6, 0, 13];
    body.extend(b"server:client\0\0\0");
    for _ in 0..=below(rng, 2) {
        let len = match below(rng, 2) {
            0 => 0,
            _ => below(rng, 32),
        };
        body.extend(KINDS[below(rng, KINDS.len())].to_be_bytes());
        body.extend((len as u16).to_be_bytes());
        // Mostly zeroes, so that the fields a parser checks first often pass.
        body.extend((0..len.next_multiple_of(4)).map(|_| match below(rng, 4) {
            0 => below(rng, 8) as u8,
            _ => 0,
        }));
    }
    let mut data = match below(rng, 4) {
        0 => vec![1, 1],
        1 => vec![0, 0x11],
        _ => vec![0, 1],
    };
    data.extend((body.len() as u16).to_be_bytes());
    data.extend(0x2112_A442u32.to_be_bytes());
    data.extend([7; 12]);
    data.extend(body);
    data
}

#[test]
fn crafted_connectivity_checks_never_leave_the_room_as_a_panic() {
    let mut net = Net::new();
    net.join("a");
    net.run(Duration::from_secs(1));
    let source = net.client("a").addr;
    // str0m indexes past the end on some of these (release and debug alike), before it has
    // checked any signature: anyone who knows the username can send them.
    for seed in [1, 2, 3, 4] {
        let mut rng = Rng::new(seed);
        for n in 0..500 {
            let data = crafted_stun(&mut rng);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = net.room.receive(
                    "a",
                    Protocol::Udp,
                    source,
                    SERVER.parse().unwrap(),
                    &data,
                    net.now,
                    &mut Out::default(),
                );
            }));
            assert!(result.is_ok(), "seed {seed} packet {n}: {data:02x?}");
        }
    }
}

/// Voice-channel listeners play their own repairs and drop the copies the server adds, which on a
/// narrow link then cost them speech; only a listener known to run without the channel needs them.
#[test]
fn copies_of_voice_that_repairs_itself_go_only_to_listeners_without_the_channel() {
    // One frame in a packet whose padding holds the channel's repairs.
    let channel = vec![0x4B, 0x41, 5, 1, 0xF7, 0, 1, 0, 0];
    let mut net = Net::new();
    let talker = net.join("talker");
    let plain = net.join("plain");
    let ours = net.join("ours");
    net.join("silent");
    // Listens only, so no voice of its own shows what it runs: its answer says.
    net.join("audience");
    net.client("audience").declares_plain = true;
    net.client("talker").frame = channel.clone();
    net.client("ours").frame = channel;
    net.run(Duration::from_secs(1));
    for name in ["plain", "ours", "silent", "audience"] {
        net.room.subscribe(name).unwrap();
        net.run(Duration::from_millis(200));
        net.answer_offers();
        net.run(Duration::from_millis(200));
    }
    net.speak("plain", plain, 10, 5);
    net.speak("ours", ours, 10, 5);
    // The channel sends packets of several frames as they are: it stays the channel's listener.
    net.client("ours").frame = vec![0x49, 1, 1];
    net.speak("ours", ours, 15, 5);
    net.lose_every = 8;
    net.speak("talker", talker, 100, 100);
    for client in &mut net.clients {
        client.payloads.clear();
    }
    net.speak("talker", talker, 200, 100);
    let mut with_copies = |name: &str| {
        let payloads = &net.client(name).payloads;
        assert!(payloads.len() > 60, "{name}: {}", payloads.len());
        payloads
            .iter()
            .filter(|payload| red::parse(payload, 1_000, 0).is_some_and(|f| f.len() > 1))
            .count()
    };
    assert!(with_copies("plain") > 50, "{}", with_copies("plain"));
    assert_eq!(with_copies("ours"), 0);
    assert_eq!(with_copies("silent"), 0);
    assert!(with_copies("audience") > 50, "{}", with_copies("audience"));
}

impl Net {
    /// One VP8 keyframe of a single packet on `mid`.
    fn show(&mut self, name: &str, mid: Mid, seq: u64) {
        let now = self.now;
        let client = self.client(name);
        let pt = client
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Vp8)
            .unwrap()
            .pt();
        let mut api = client.rtc.direct_api();
        api.stream_tx_by_mid(mid, None)
            .unwrap()
            .write_rtp(
                pt,
                SeqNo::from(seq),
                seq as u32 * 9_000,
                now,
                true,
                ExtensionValues::default(),
                false,
                [vec![0x10], vec![0; 40]].concat(),
            )
            .unwrap();
    }
}

/// A screen's keyframe is large: on a narrow link it takes over a second to arrive. A listener
/// asks again all that time, and a publisher asked again makes another, without end.
#[test]
fn a_screen_is_not_asked_for_another_keyframe_while_one_is_still_on_its_way() {
    let mut net = Net::new();
    let screen = net.join_with("a", &[MediaKind::Video])[0];
    net.room.mark_screen_share_mid("a", &screen.to_string());
    net.join("b");
    net.run(Duration::from_secs(1));
    net.show("a", screen, 100);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    for seq in 101..110 {
        net.show("a", screen, seq);
        net.run(Duration::from_millis(100));
    }
    let ssrc = net
        .client("b")
        .ssrc
        .expect("the screen reaches the listener");
    // Past what joining asked for.
    net.run(Duration::from_secs(5));
    net.client("a").keyframe_requests = 0;
    for _ in 0..30 {
        let mut api = net.client("b").rtc.direct_api();
        api.stream_rx(&ssrc)
            .unwrap()
            .request_keyframe(KeyframeRequestKind::Pli);
        net.run(Duration::from_millis(200));
    }
    let asked = net.client("a").keyframe_requests;
    assert!((2..=3).contains(&asked), "{asked} in 6 s");
    // One arrives: whoever joins a moment later does not wait out the three seconds.
    net.show("a", screen, 110);
    net.run(Duration::from_millis(600));
    net.client("a").keyframe_requests = 0;
    let mut api = net.client("b").rtc.direct_api();
    api.stream_rx(&ssrc)
        .unwrap()
        .request_keyframe(KeyframeRequestKind::Pli);
    net.run(Duration::from_millis(200));
    assert_eq!(net.client("a").keyframe_requests, 1);
}

/// A subscription offer lists, for each track, what its publisher can send and no more: the
/// rest is kilobytes on the way. A later publisher with another codec gets its own.
#[test]
fn a_track_is_offered_with_the_codecs_its_publisher_has() {
    let mut net = Net::new();
    net.join_as("vp8", &[MediaKind::Video], |c| {
        c.clear_codecs().enable_vp8(true)
    });
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    let first = net.offers.last().unwrap().1.clone();
    assert!(
        first.contains(" VP8/90000") && !first.contains(" H264/90000"),
        "{first}"
    );
    assert!(!first.contains(" VP9/90000"), "{first}");
    net.answer_offers();
    net.join_as("h264", &[MediaKind::Video], |c| {
        c.clear_codecs().enable_h264(true)
    });
    net.run(Duration::from_secs(1));
    let second = net.offers.last().unwrap().1.clone();
    let sections: Vec<&str> = second
        .split("\nm=")
        .filter(|s| s.starts_with("video"))
        .collect();
    assert_eq!(sections.len(), 2, "{second}");
    assert!(
        sections[0].contains(" VP8/90000") && !sections[0].contains(" H264/"),
        "{second}"
    );
    assert!(
        sections[1].contains(" H264/90000") && !sections[1].contains(" VP8/"),
        "{second}"
    );
    // The listener takes it, H264 and all.
    net.answer_offers();
}

impl Net {
    /// One AV1 packet on `mid`: the whole of a keyframe, or of the frame after one.
    fn show_av1(&mut self, name: &str, mid: Mid, seq: u64, keyframe: bool) {
        let now = self.now;
        let client = self.client(name);
        let pt = client
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Av1)
            .unwrap()
            .pt();
        let header = if keyframe { 0x18 } else { 0x10 };
        let mut api = client.rtc.direct_api();
        api.stream_tx_by_mid(mid, None)
            .unwrap()
            .write_rtp(
                pt,
                SeqNo::from(seq),
                seq as u32 * 9_000,
                now,
                true,
                ExtensionValues::default(),
                false,
                [vec![header], vec![0; 40]].concat(),
            )
            .unwrap();
    }

    /// One AV1 keyframe of `packets` packets, the first numbered `seq`.
    fn large_av1_keyframe(&mut self, name: &str, mid: Mid, seq: u64, packets: u64) {
        let now = self.now;
        let client = self.client(name);
        let pt = client
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Av1)
            .unwrap()
            .pt();
        let mut api = client.rtc.direct_api();
        let stream = api.stream_tx_by_mid(mid, None).unwrap();
        for n in 0..packets {
            // N: a new sequence starts here. Z: this goes on from the packet before.
            let header = if n == 0 { 0x18 } else { 0x90 };
            stream
                .write_rtp(
                    pt,
                    SeqNo::from(seq + n),
                    seq as u32 * 9_000,
                    now,
                    n + 1 == packets,
                    ExtensionValues::default(),
                    false,
                    [vec![header], vec![0; 1_000]].concat(),
                )
                .unwrap();
        }
    }

    /// Packet `n` of an AV1 keyframe numbered from `seq`, its last if `last`.
    fn av1_keyframe_packet(&mut self, name: &str, mid: Mid, seq: u64, n: u64, last: bool) {
        let now = self.now;
        let client = self.client(name);
        let pt = client
            .rtc
            .codec_config()
            .params()
            .iter()
            .find(|p| p.spec().codec == Codec::Av1)
            .unwrap()
            .pt();
        let header = if n == 0 { 0x18 } else { 0x90 };
        let mut api = client.rtc.direct_api();
        api.stream_tx_by_mid(mid, None)
            .unwrap()
            .write_rtp(
                pt,
                SeqNo::from(seq + n),
                seq as u32 * 9_000,
                now,
                last,
                ExtensionValues::default(),
                false,
                [vec![header], vec![0; 1_000]].concat(),
            )
            .unwrap();
    }

    /// A publisher whose offer names AV1 first on its screen, as our client's does.
    fn join_screen(&mut self, name: &'static str) -> Mid {
        self.av1_first = true;
        let mid = self.join_with(name, &[MediaKind::Video])[0];
        self.av1_first = false;
        mid
    }

    /// The newest screen section offered to or answered for `name`: its codecs in order.
    fn screen_codecs(&self, name: &str, mid: Mid) -> Vec<String> {
        let sdp = &self
            .offers
            .iter()
            .rfind(|(peer, _)| peer == name)
            .unwrap()
            .1;
        codecs_of(sdp, mid)
    }

    /// Answer `name`'s offers as a browser without AV1 does.
    fn answer_without_av1(&mut self, name: &str) {
        let (mine, others): (Vec<_>, Vec<_>) = std::mem::take(&mut self.offers)
            .into_iter()
            .partition(|(peer, _)| peer == name);
        for (_, sdp) in mine {
            let mids = sdp
                .lines()
                .filter_map(|l| l.strip_prefix("a=mid:"))
                .map(Mid::from)
                .collect();
            let offer = crate::screen::choose(&sdp, &mids, false);
            self.offers = vec![(name.to_string(), offer)];
            self.answer_offers();
        }
        self.offers = others;
    }
}

/// The names of the codecs of the section of `mid`, in the order of its `m=` line.
fn codecs_of(sdp: &str, mid: Mid) -> Vec<String> {
    let section = sdp
        .split("\nm=")
        .find(|section| section.lines().any(|l| l == format!("a=mid:{mid}")))
        .unwrap();
    section
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .skip(3)
        .filter_map(|pt| {
            let line = section
                .lines()
                .find_map(|l| l.strip_prefix(&format!("a=rtpmap:{pt} ")))?;
            line.split('/').next().map(str::to_string)
        })
        .filter(|name| name == "AV1" || name == "VP8")
        .collect()
}

/// The publisher's keyframe is here at once and takes a slow listener seconds. Asked for another as
/// soon as it asks, the publisher fills the queue with keyframes none of which gets through.
#[test]
fn a_listener_still_being_sent_a_screen_keyframe_does_not_make_another() {
    let mut net = Net::new();
    let screen = net.join_screen("a");
    net.room.mark_screen_share_mid("a", &screen.to_string());
    net.join("b");
    net.run(Duration::from_secs(1));
    net.show_av1("a", screen, 100, true);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.show_av1("a", screen, 101, true);
    net.run(Duration::from_secs(5));
    let ssrc = net
        .client("b")
        .ssrc
        .expect("the screen reaches the listener");
    let ask = |net: &mut Net| {
        net.client("a").keyframe_requests = 0;
        let mut api = net.client("b").rtc.direct_api();
        api.stream_rx(&ssrc)
            .unwrap()
            .request_keyframe(KeyframeRequestKind::Pli);
        net.run(Duration::from_millis(200));
        net.client("a").keyframe_requests
    };
    net.large_av1_keyframe("a", screen, 102, 300);
    net.run(Duration::from_millis(700));
    assert_eq!(ask(&mut net), 0);
    // All of it has left: what the listener asks for now is asked of the publisher.
    net.run(Duration::from_secs(5));
    assert_eq!(ask(&mut net), 1);
}

#[test]
fn an_av1_screen_starts_on_a_keyframe_without_layers() {
    let mut net = Net::new();
    let screen = net.join_screen("a");
    net.room.mark_screen_share_mid("a", &screen.to_string());
    net.join("b");
    net.run(Duration::from_secs(1));
    net.show_av1("a", screen, 100, true);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    // Nothing until a keyframe.
    net.client("b").payloads.clear();
    net.show_av1("a", screen, 101, false);
    net.run(Duration::from_millis(100));
    assert!(net.client("b").payloads.is_empty());
    net.show_av1("a", screen, 102, true);
    net.run(Duration::from_millis(100));
    net.show_av1("a", screen, 103, false);
    net.run(Duration::from_millis(100));
    let headers: Vec<u8> = net.client("b").payloads.iter().map(|p| p[0]).collect();
    assert_eq!(headers, [0x18, 0x10]);
}

/// A narrow uplink takes seconds to carry a screen keyframe, and a listener waiting for the
/// picture asks all that time. Passed on, the publisher makes another behind the first, and the
/// uplink's queue, with the voice in it, never empties.
#[test]
fn a_screen_keyframe_still_on_its_way_up_is_not_asked_for_again() {
    let mut net = Net::new();
    let screen = net.join_screen("a");
    net.room.mark_screen_share_mid("a", &screen.to_string());
    net.join("b");
    net.run(Duration::from_secs(1));
    net.show_av1("a", screen, 100, true);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.show_av1("a", screen, 101, true);
    net.run(Duration::from_secs(5));
    let ssrc = net
        .client("b")
        .ssrc
        .expect("the screen reaches the listener");
    net.client("a").keyframe_requests = 0;
    let ask = |net: &mut Net| {
        let mut api = net.client("b").rtc.direct_api();
        api.stream_rx(&ssrc)
            .unwrap()
            .request_keyframe(KeyframeRequestKind::Pli);
    };
    // A packet every 400 ms for 6 s.
    for n in 0..15 {
        net.av1_keyframe_packet("a", screen, 102, n, false);
        net.run(Duration::from_millis(200));
        ask(&mut net);
        net.run(Duration::from_millis(200));
    }
    assert_eq!(net.client("a").keyframe_requests, 0);
    // No more of it comes, so it is not coming: now one is asked for.
    net.run(Duration::from_secs(2));
    ask(&mut net);
    net.run(Duration::from_millis(200));
    assert_eq!(net.client("a").keyframe_requests, 1);
    // One that is all here is not on its way, though nobody was waiting to start on it.
    net.show_av1("a", screen, 200, true);
    net.run(Duration::from_millis(600));
    ask(&mut net);
    net.run(Duration::from_millis(200));
    assert_eq!(net.client("a").keyframe_requests, 2);
}

#[test]
fn the_screen_goes_without_av1_while_someone_cannot_play_it() {
    let mut net = Net::new();
    let screen = net.join_screen("a");
    net.room.mark_screen_share_mid("a", &screen.to_string());
    net.join("b");
    net.room.subscribe("a").unwrap();
    net.run(Duration::from_secs(1));
    net.show_av1("a", screen, 100, true);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    // The publisher is offered b's voice: its screen is still AV1, named first.
    assert_eq!(net.screen_codecs("a", screen), ["AV1", "VP8"]);
    net.answer_offers();
    net.run(Duration::from_millis(200));
    // Someone without AV1 joins mid-share.
    net.join("c");
    net.room.subscribe("c").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_without_av1("c");
    net.run(Duration::from_millis(200));
    // The publisher answers about c's voice, and is then told.
    net.answer_offers();
    net.run(Duration::from_millis(200));
    assert_eq!(net.screen_codecs("a", screen), ["VP8"]);
    net.answer_offers();
    // It leaves: AV1 comes back, but not at once.
    net.room.remove_peer("c");
    net.run(Duration::from_secs(5));
    net.answer_offers();
    net.run(Duration::from_secs(30));
    assert_eq!(net.screen_codecs("a", screen), ["AV1", "VP8"]);
}

/// A client built on str0m cannot send this much itself, so a packet it received is handed to
/// the room as one of the talker's.
#[test]
fn a_packet_too_large_to_forward_is_dropped_and_the_room_lives() {
    let mut net = Net::new();
    let mid = net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.speak("a", mid, 100, 5);
    let pt = net
        .client("a")
        .rtc
        .codec_config()
        .params()
        .iter()
        .find(|p| p.spec().codec == Codec::Opus)
        .unwrap()
        .pt();
    let mut packet = net.client("b").last_heard.take().unwrap();
    packet.header.payload_type = pt;
    packet.seq_no = SeqNo::from(105);
    packet.header.timestamp = 105 * 960;
    packet.payload = vec![1; 3_000];
    let mut out = Out::default();
    let mut touched = Default::default();
    net.room
        .route("a", mid, packet, net.now, &mut out, &mut touched);
    net.room
        .drive(touched.into_iter().collect(), net.now, &mut out);
    net.client("b").heard.clear();
    net.speak("a", mid, 106, 20);
    let heard = net.client("b").heard.len();
    assert!(heard >= 18, "{heard}");
}

#[test]
fn a_panic_in_one_peers_connection_removes_that_peer_only() {
    let mut net = Net::new();
    net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.break_peer("b");
    let mut out = Out::default();
    net.room
        .drive(vec!["b".into(), "a".into()], net.now, &mut out);
    assert!(net.room.has_peer("a") && !net.room.has_peer("b"));
    // The application hears of it.
    assert!(out.events.iter().any(|event| matches!(
        event,
        Event::IceStateChanged { peer, connected: false, .. } if peer == "b"
    )));
}

#[test]
fn a_keyframe_is_copied_out_whole_only_for_a_listener_moving_to_its_layer() {
    let (mut net, mid) = Net::filming();
    let before = crate::room::WHOLE_BUILT.get();
    // Keyframes among these, and nobody changes layer.
    net.film("a", mid, 401, 250);
    assert_eq!(crate::room::WHOLE_BUILT.get(), before);
}

#[test]
fn nothing_is_kept_for_resending_a_publication_that_has_gone() {
    let (mut net, _) = Net::filming();
    assert_eq!(net.room.kept_for_resends("b"), (1, 1));
    net.room.remove_peer("a");
    net.run(Duration::from_millis(200));
    net.answer_offers();
    assert_eq!(net.room.kept_for_resends("b"), (0, 0));
}

#[test]
fn asking_to_subscribe_while_the_offer_is_on_its_way_brings_no_second_one() {
    let mut net = Net::new();
    net.join("a");
    net.join("b");
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    assert_eq!(net.offers.len(), 1);
    net.room.subscribe("b").unwrap();
    net.answer_offers();
    net.run(Duration::from_millis(200));
    assert!(net.offers.is_empty(), "{}", net.offers.len());
}

/// A listener whose browser offers to be told how long to hold a picture, or does not.
fn listener(net: &mut Net, offers_it: bool) {
    match offers_it {
        true => net.join_as("b", &[MediaKind::Audio], |mut config| {
            config.extension_map().set(6, Extension::PlayoutDelay);
            config
        }),
        false => net.join_as("b", &[MediaKind::Audio], |config| config),
    };
}

/// The playout delay, if any, on what "b" last received.
fn told(net: &mut Net) -> (Option<MediaTime>, Option<MediaTime>) {
    let packet = net.client("b").last_heard.take().expect("nothing arrived");
    let values = packet.header.ext_vals;
    (values.play_delay_min, values.play_delay_max)
}

/// The camera is to be shown as soon as it can be decoded. A screen and a voice are not said
/// anything about, and nor is anything to a browser that did not offer to be.
#[test]
fn only_the_camera_is_to_be_shown_at_once() {
    let at_once = (
        Some(MediaTime::from_hundredths(0)),
        Some(MediaTime::from_hundredths(10)),
    );
    for offers_it in [true, false] {
        let mut net = Net::new();
        let camera = net.join_with("a", &[MediaKind::Video])[0];
        listener(&mut net, offers_it);
        net.run(Duration::from_secs(1));
        net.show("a", camera, 100);
        net.run(Duration::from_millis(100));
        net.room.subscribe("b").unwrap();
        net.run(Duration::from_millis(200));
        net.answer_offers();
        net.run(Duration::from_millis(200));
        net.show("a", camera, 101);
        net.run(Duration::from_millis(500));
        let expected = if offers_it { at_once } else { (None, None) };
        assert_eq!(told(&mut net), expected, "offered: {offers_it}");
    }

    let mut net = Net::new();
    let screen = net.join_screen("a");
    net.room.mark_screen_share_mid("a", &screen.to_string());
    listener(&mut net, true);
    net.run(Duration::from_secs(1));
    net.show_av1("a", screen, 100, true);
    net.run(Duration::from_millis(100));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.show_av1("a", screen, 101, true);
    net.run(Duration::from_millis(500));
    assert_eq!(told(&mut net), (None, None), "screen");

    let mut net = Net::new();
    let voice = net.join_with("a", &[MediaKind::Audio])[0];
    listener(&mut net, true);
    net.run(Duration::from_secs(1));
    net.room.subscribe("b").unwrap();
    net.run(Duration::from_millis(200));
    net.answer_offers();
    net.run(Duration::from_millis(200));
    net.speak("a", voice, 100, 5);
    assert_eq!(told(&mut net), (None, None), "voice");
}
