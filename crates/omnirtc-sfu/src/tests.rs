//! A room driven by real str0m clients over an in-memory network: no sockets, no clock.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer};
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{ExtensionValues, SeqNo, Ssrc};
use str0m::{Candidate, Event as RtcEvent, Input, Output, Rtc};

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
}

impl Client {
    fn drain(&mut self, out: &mut Vec<(SocketAddr, Vec<u8>)>) {
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(_) => return,
                Output::Transmit(t) => out.push((self.addr, t.contents.to_vec())),
                Output::Event(RtcEvent::Connected) => self.connected = true,
                Output::Event(RtcEvent::RtpPacket(packet)) => self.heard.push(*packet.seq_no),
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
}

impl Net {
    fn new() -> Self {
        Net {
            room: Room::new(SERVER.parse().unwrap(), None, true),
            clients: Vec::new(),
            now: Instant::now(),
            offers: Vec::new(),
        }
    }

    /// Join, offering one audio track.
    fn join(&mut self, name: &'static str) -> Mid {
        let addr: SocketAddr = format!("198.51.100.{}:5000", self.clients.len() + 1)
            .parse()
            .unwrap();
        let mut rtc = Rtc::builder().set_rtp_mode(true).build(self.now);
        rtc.add_local_candidate(Candidate::host(addr, Protocol::Udp).unwrap());
        self.room
            .add_peer(name, Permissions::all(), false, self.now)
            .unwrap();
        let mut api = rtc.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let answer = self
            .room
            .accept_offer(name, &offer.to_sdp_string())
            .unwrap();
        rtc.sdp_api()
            .accept_answer(pending, SdpAnswer::from_sdp_string(&answer).unwrap())
            .unwrap();
        self.clients.push(Client {
            name,
            rtc,
            addr,
            connected: false,
            heard: Vec::new(),
        });
        mid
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
                let Some(client) = self
                    .clients
                    .iter_mut()
                    .find(|c| c.addr == datagram.destination)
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

    fn answer_offers(&mut self) {
        for (name, sdp) in std::mem::take(&mut self.offers) {
            let offer = SdpOffer::from_sdp_string(&sdp).unwrap();
            let answer = self
                .client(&name)
                .rtc
                .sdp_api()
                .accept_offer(offer)
                .unwrap();
            self.room
                .accept_answer(&name, &answer.to_sdp_string(), self.now)
                .unwrap();
        }
    }

    fn speak(&mut self, name: &str, mid: Mid, from: u64, count: u64) {
        for seq in from..from + count {
            let now = self.now;
            let client = self.client(name);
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
                    vec![1; 40],
                )
                .unwrap();
            self.run(Duration::from_millis(20));
        }
    }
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
