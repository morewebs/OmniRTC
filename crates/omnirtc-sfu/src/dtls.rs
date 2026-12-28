//! str0m's DTLS 1.2 without the cookie round trip, from a newer dimpl than it ships with.
//!
//! A DTLS cookie proves that the address a handshake comes from receives what is sent there.
//! Here nothing reaches DTLS before that address has passed an ICE connectivity check made with
//! the peer's password (see `Server::dispatch`), so the cookie added only a round trip.
//!
//! Not DTLS 1.3, though it would save a browser one more round trip. A browser takes its side of
//! a 1.3 handshake to be done once it has sent its last flight, and Chrome 159 was seen not to
//! send that flight again when it was lost: the server never connected, and the join hung.
//!
//! A join must not wait long on a lost packet. The library doubles its wait at every resend and
//! answers a repeated flight only once in each, and gives up for good after four: at 30% loss a
//! join took 10 s and more, or never ended. So its timers are short and it does not give up
//! before the handshake's own time is out, and beside them the last flight goes again as it is:
//! every so often while nothing answers it, and at once when the peer repeats a flight of its
//! own. An encrypted record that arrived before is dropped unread; a plain one is read again, and
//! a peer may answer it. A few kilobytes, once per join, and nothing where the answer comes in time.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::crypto::dtls::{
    DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, KeyingMaterial, SrtpProfile,
};
use str0m::crypto::{CryptoError, CryptoProvider};

/// str0m's own provider with this DTLS in place of its own.
pub(crate) fn provider() -> CryptoProvider {
    static DTLS: Provider = Provider;
    CryptoProvider {
        dtls_provider: &DTLS,
        ..str0m::crypto::from_feature_flags()
    }
}

#[derive(Debug)]
struct Provider;

impl DtlsProvider for Provider {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        str0m::crypto::from_feature_flags()
            .dtls_provider
            .generate_certificate()
    }

    fn new_dtls(&self, cert: &DtlsCert) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        Ok(Box::new(Instance::new(cert, dimpl::Dtls::new_12)?))
    }
}

/// The library's wait before it first sends a flight again; longer than most round trips.
const FIRST_RESEND: Duration = Duration::from_millis(300);
/// Doubled each time; more of them than fit in the handshake's own time.
const RESENDS: usize = 16;
/// A flight goes again as it is this long after it was last made, then every `COPY_EVERY`, then,
/// after `QUICK_COPIES`, every `SLOW_COPY_EVERY` until `MOST_COPIES`.
const FIRST_COPY: Duration = Duration::from_millis(300);
const COPY_EVERY: Duration = Duration::from_millis(150);
const QUICK_COPIES: u32 = 10;
const SLOW_COPY_EVERY: Duration = Duration::from_millis(500);
const MOST_COPIES: u32 = 30;

const HELLO_VERIFY_REQUEST: u8 = 3;

/// The datagram, but of one that opens with a request for a cookie only the first record. A peer
/// asks again for every hello that reaches it and may put the requests in one datagram, on which
/// the library never accepts any of them.
fn one_request(packet: &[u8]) -> &[u8] {
    let request = packet.first() == Some(&22)
        && packet.get(3..5) == Some(&[0, 0])
        && packet.get(13) == Some(&HELLO_VERIFY_REQUEST);
    match packet.get(11..13) {
        Some(&[high, low]) if request => packet
            .get(..13 + usize::from(u16::from_be_bytes([high, low])))
            .unwrap_or(packet),
        _ => packet,
    }
}

/// Where the datagram is cut: at its second plain handshake record, or at its end.
///
/// The library files what it cannot use yet under the first message of the datagram it came in.
/// A message that came in two datagrams which begin differently is then held twice, is put
/// together from both, and never has the right length: the handshake stays there for good. A peer
/// that answers two copies of our flight at once, both answers packed into its datagrams, sends
/// just that. In pieces that each begin with their own message, the second copy is known.
fn first_message(packet: &[u8]) -> usize {
    let mut at = 0;
    while let Some(header) = packet.get(at..at + 13) {
        if at > 0 && header[0] == 22 && header[3..5] == [0, 0] {
            return at;
        }
        at += 13 + usize::from(u16::from_be_bytes([header[11], header[12]]));
    }
    packet.len()
}

/// The message numbers, plus one, of the handshake messages that begin in this datagram and are
/// not encrypted: the first and the last.
fn messages(mut packet: &[u8]) -> Option<(u16, u16)> {
    let mut found: Option<(u16, u16)> = None;
    // A record: type, version, epoch, sequence number, length. A handshake message in it: type,
    // length, message number, offset, length.
    while let Some(header) = packet.get(..13) {
        let length = usize::from(u16::from_be_bytes([header[11], header[12]]));
        let Some(body) = packet.get(13..13 + length) else {
            break;
        };
        // A request for a cookie answers each copy of a hello: that it comes again says nothing
        // of what was lost.
        if header[0] == 22
            && header[3..5] == [0, 0]
            && body.len() >= 12
            && body[0] != HELLO_VERIFY_REQUEST
            && body[6..9] == [0, 0, 0]
        {
            let next = u16::from_be_bytes([body[4], body[5]]).saturating_add(1);
            found = Some(found.map_or((next, next), |(a, b)| (a.min(next), b.max(next))));
        }
        packet = &packet[13 + length..];
    }
    found
}

/// The last flight, and when to send it again.
#[derive(Debug, Default)]
struct Flight {
    packets: Vec<Vec<u8>>,
    /// Copies of them waiting to go.
    going: VecDeque<Vec<u8>>,
    /// What the library sends next is a new flight, or the same one made anew.
    replaced: bool,
    /// The wait for the first copy has not begun: it does at the next tick.
    unarmed: bool,
    next: Option<Instant>,
    copies: u32,
    /// The peer's messages seen so far.
    heard: u16,
    connected: bool,
}

impl Flight {
    fn copy(&mut self) {
        if !self.connected && self.copies < MOST_COPIES && self.going.is_empty() {
            self.copies += 1;
            self.going.extend(self.packets.iter().cloned());
        }
    }

    fn received(&mut self, packet: &[u8]) {
        self.replaced = true;
        if let Some((first, last)) = messages(packet) {
            // A flight of the peer's all over again: ours did not reach it.
            if first <= self.heard {
                self.copy();
            }
            self.heard = self.heard.max(last);
        }
    }

    fn sent(&mut self, packet: &[u8]) {
        if std::mem::take(&mut self.replaced) {
            self.packets.clear();
            self.going.clear();
            self.unarmed = true;
        }
        if !self.connected {
            self.packets.push(packet.to_vec());
        }
    }

    fn connected(&mut self) {
        self.connected = true;
        self.unarmed = false;
        self.next = None;
        self.packets.clear();
    }

    fn tick(&mut self, now: Instant) {
        // The library may be about to make the flight anew.
        self.replaced = true;
        if std::mem::take(&mut self.unarmed) {
            self.next = Some(now + FIRST_COPY);
        } else if self.next.is_some_and(|at| now >= at) {
            self.copy();
            let wait = match self.copies {
                n if n < QUICK_COPIES => COPY_EVERY,
                _ => SLOW_COPY_EVERY,
            };
            self.next = (self.copies < MOST_COPIES).then(|| now + wait);
        }
    }
}

type Start = fn(Arc<dimpl::Config>, dimpl::DtlsCertificate, Instant) -> dimpl::Dtls;

impl Instance {
    fn new(cert: &DtlsCert, start: Start) -> Result<Self, CryptoError> {
        let config = dimpl::Config::builder()
            .use_server_cookie(false)
            .flight_start_rto(FIRST_RESEND)
            .flight_retries(RESENDS)
            .build()
            .map_err(|e| CryptoError::Other(format!("DTLS configuration: {e}")))?;
        Ok(Instance {
            config: Arc::new(config),
            certificate: dimpl::DtlsCertificate {
                certificate: cert.certificate.clone(),
                private_key: cert.private_key.clone(),
            },
            start,
            active: false,
            dtls: None,
            flight: Flight::default(),
            clock: Instant::now(),
        })
    }
}

#[derive(Debug)]
struct Instance {
    config: Arc<dimpl::Config>,
    certificate: dimpl::DtlsCertificate,
    start: Start,
    active: bool,
    /// Made at the first tick, which is when its clock starts.
    dtls: Option<dimpl::Dtls>,
    flight: Flight,
    /// The time of the last tick.
    clock: Instant,
}

fn failed(error: dimpl::Error) -> DtlsImplError {
    DtlsImplError::CryptoError(error.to_string())
}

impl DtlsInstance for Instance {
    fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        match &mut self.dtls {
            Some(dtls) => {
                self.flight.received(packet);
                let mut rest = one_request(packet);
                loop {
                    let (piece, after) = rest.split_at(first_message(rest));
                    dtls.handle_packet(piece).map_err(failed)?;
                    if after.is_empty() {
                        break Ok(());
                    }
                    rest = after;
                }
            }
            None => Ok(()),
        }
    }

    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        // Nothing to do until something else happens.
        let idle = || DtlsOutput::Timeout(Instant::now() + Duration::from_secs(86_400));
        let Some(dtls) = &mut self.dtls else {
            return idle();
        };
        if let Some(copy) = self.flight.going.front()
            && copy.len() <= buf.len()
        {
            let length = copy.len();
            buf[..length].copy_from_slice(copy);
            self.flight.going.pop_front();
            return DtlsOutput::Packet(&buf[..length]);
        }
        match dtls.poll_output(buf) {
            dimpl::Output::Packet(packet) => {
                self.flight.sent(packet);
                DtlsOutput::Packet(packet)
            }
            // A time already passed brings a tick at once, which starts the wait for a copy.
            dimpl::Output::Timeout(_) if self.flight.unarmed => DtlsOutput::Timeout(self.clock),
            dimpl::Output::Timeout(at) => {
                DtlsOutput::Timeout(self.flight.next.map_or(at, |next| at.min(next)))
            }
            dimpl::Output::Connected => {
                self.flight.connected();
                DtlsOutput::Connected
            }
            dimpl::Output::PeerCert(der) => DtlsOutput::PeerCert(der),
            dimpl::Output::ApplicationData(data) => DtlsOutput::ApplicationData(data),
            dimpl::Output::KeyingMaterial(material, profile) => {
                let profile = match profile {
                    dimpl::SrtpProfile::AEAD_AES_256_GCM => SrtpProfile::AeadAes256Gcm,
                    dimpl::SrtpProfile::AEAD_AES_128_GCM => SrtpProfile::AeadAes128Gcm,
                    dimpl::SrtpProfile::AES128_CM_SHA1_80 => SrtpProfile::Aes128CmSha1_80,
                    // Only the three above are offered.
                    _ => return idle(),
                };
                DtlsOutput::KeyingMaterial(KeyingMaterial::new(&material), profile)
            }
            // Its close, or more than str0m's buffer takes (a certificate of over 2000 bytes).
            _ => idle(),
        }
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        let dtls = self.dtls.get_or_insert_with(|| {
            let mut dtls = (self.start)(self.config.clone(), self.certificate.clone(), now);
            dtls.set_active(self.active);
            dtls
        });
        self.clock = now;
        self.flight.tick(now);
        dtls.handle_timeout(now).map_err(failed)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<(), DtlsImplError> {
        match &mut self.dtls {
            Some(dtls) => dtls.send_application_data(data).map(drop).map_err(failed),
            None => Ok(()),
        }
    }

    fn is_active(&self) -> bool {
        self.active
    }
}

#[cfg(test)]
mod tests {
    use omnirtc_sim::Rng;

    use super::*;

    fn below(rng: &mut Rng, n: usize) -> usize {
        (rng.unit() * n as f64) as usize
    }

    /// A client that offers both versions, as a current browser does.
    #[derive(Debug)]
    struct Browser;

    impl DtlsProvider for Browser {
        fn generate_certificate(&self) -> Option<DtlsCert> {
            Provider.generate_certificate()
        }

        fn new_dtls(&self, cert: &DtlsCert) -> Result<Box<dyn DtlsInstance>, CryptoError> {
            Ok(Box::new(Instance::new(cert, dimpl::Dtls::new_auto)?))
        }
    }

    #[derive(Default)]
    struct Seen {
        packets: Vec<Vec<u8>>,
        connected: bool,
        keys: Option<(Vec<u8>, String)>,
        certificate: bool,
    }

    fn drain(side: &mut dyn DtlsInstance, seen: &mut Seen) {
        let mut buf = vec![0; 2000];
        loop {
            match side.poll_output(&mut buf) {
                DtlsOutput::Packet(packet) => seen.packets.push(packet.to_vec()),
                DtlsOutput::Connected => seen.connected = true,
                DtlsOutput::PeerCert(_) => seen.certificate = true,
                DtlsOutput::KeyingMaterial(material, profile) => {
                    seen.keys = Some((material.to_vec(), format!("{profile:?}")));
                }
                DtlsOutput::ApplicationData(_) => {}
                DtlsOutput::Timeout(_) => return,
            }
        }
    }

    struct Handshake {
        /// Round trips the client began before it was connected, and before the server was.
        client_after: usize,
        server_after: usize,
        client: Seen,
        server: Seen,
        /// The server's first datagrams.
        first_reply: Vec<Vec<u8>>,
    }

    /// Whole flights cross in turn, so that each turn there and back is one round trip.
    fn handshake(
        client: &dyn DtlsProvider,
        mut damage: impl FnMut(&mut Vec<Vec<u8>>),
    ) -> Handshake {
        let server = provider().dtls_provider;
        let certificate = server.generate_certificate().unwrap();
        let mut server = server.new_dtls(&certificate).unwrap();
        let certificate = client.generate_certificate().unwrap();
        let mut client = client.new_dtls(&certificate).unwrap();
        let now = Instant::now();
        client.set_active(true);
        server.set_active(false);
        client.handle_timeout(now).unwrap();
        server.handle_timeout(now).unwrap();
        // As str0m does, to set a client going.
        let _ = client.handle_packet(&[]);
        let mut done = Handshake {
            client_after: 0,
            server_after: 0,
            client: Seen::default(),
            server: Seen::default(),
            first_reply: Vec::new(),
        };
        drain(&mut *client, &mut done.client);
        for turn in 1..=6 {
            let mut up = std::mem::take(&mut done.client.packets);
            damage(&mut up);
            for packet in up {
                let _ = server.handle_packet(&packet);
                drain(&mut *server, &mut done.server);
            }
            let mut down = std::mem::take(&mut done.server.packets);
            if turn == 1 {
                done.first_reply = down.clone();
            }
            if done.server.connected && done.server_after == 0 {
                done.server_after = turn;
            }
            damage(&mut down);
            for packet in down {
                let _ = client.handle_packet(&packet);
                drain(&mut *client, &mut done.client);
            }
            if done.client.connected && done.client_after == 0 {
                done.client_after = turn;
            }
        }
        done
    }

    fn asks_for_a_cookie(flight: &[Vec<u8>]) -> bool {
        // A DTLS 1.2 handshake record holding a HelloVerifyRequest.
        flight.iter().any(|p| p[0] == 22 && p.get(13) == Some(&3))
    }

    fn agreed(done: &Handshake) {
        assert!(done.client.certificate && done.server.certificate);
        assert!(done.client.keys.is_some());
        assert_eq!(done.client.keys, done.server.keys);
    }

    /// A current browser offers 1.3 as well, and is answered in 1.2: see the top of this file.
    #[test]
    fn a_client_that_offers_dtls_13_is_answered_in_1_2_without_a_cookie() {
        let done = handshake(&Browser, |_| {});
        assert!(!asks_for_a_cookie(&done.first_reply));
        assert_eq!((done.client_after, done.server_after), (2, 2));
        agreed(&done);
    }

    /// str0m's own DTLS stands for an older browser: DTLS 1.2 only.
    #[test]
    fn a_client_that_speaks_dtls_12_only_is_not_asked_for_a_cookie() {
        let older = str0m::crypto::from_feature_flags().dtls_provider;
        let done = handshake(older, |_| {});
        assert!(!asks_for_a_cookie(&done.first_reply));
        assert_eq!((done.client_after, done.server_after), (2, 2));
        agreed(&done);
    }

    /// Every flight either side sends is lost once, over 30 s of the clock.
    #[test]
    fn a_handshake_that_loses_a_flight_is_made_good() {
        let older = str0m::crypto::from_feature_flags().dtls_provider;
        for client in [&Browser as &dyn DtlsProvider, older] {
            // The client's first and second flight.
            for lost in [1, 2] {
                assert!(connects_without(client, lost), "{client:?} flight {lost}");
            }
        }
    }

    fn connects_without(client: &dyn DtlsProvider, lost: usize) -> bool {
        connects(client, provider().dtls_provider, lost)
    }

    fn connects(client: &dyn DtlsProvider, server: &dyn DtlsProvider, lost: usize) -> bool {
        let certificate = server.generate_certificate().unwrap();
        let mut server = server.new_dtls(&certificate).unwrap();
        let certificate = client.generate_certificate().unwrap();
        let mut client = client.new_dtls(&certificate).unwrap();
        let mut now = Instant::now();
        client.set_active(true);
        server.set_active(false);
        client.handle_timeout(now).unwrap();
        server.handle_timeout(now).unwrap();
        let _ = client.handle_packet(&[]);
        let (mut up, mut down) = (Seen::default(), Seen::default());
        let mut flights = 0;
        for _ in 0..600 {
            drain(&mut *client, &mut up);
            let flight = std::mem::take(&mut up.packets);
            flights += usize::from(!flight.is_empty());
            if flights != lost || flight.is_empty() {
                for packet in flight {
                    let _ = server.handle_packet(&packet);
                }
            }
            drain(&mut *server, &mut down);
            for packet in std::mem::take(&mut down.packets) {
                let _ = client.handle_packet(&packet);
            }
            drain(&mut *client, &mut up);
            if up.connected && down.connected {
                return true;
            }
            now += Duration::from_millis(50);
            client.handle_timeout(now).unwrap();
            server.handle_timeout(now).unwrap();
        }
        false
    }

    /// Two copies of our flight reach the older library before it has sent anything: it answers
    /// each, and packs the two answers so that the end of the second has a datagram to itself.
    #[test]
    fn two_answers_in_one_go_do_not_stop_the_handshake() {
        let older = str0m::crypto::from_feature_flags().dtls_provider;
        let server = provider().dtls_provider;
        let certificate = server.generate_certificate().unwrap();
        let mut server = server.new_dtls(&certificate).unwrap();
        let certificate = older.generate_certificate().unwrap();
        let mut client = older.new_dtls(&certificate).unwrap();
        let now = Instant::now();
        client.set_active(true);
        server.set_active(false);
        client.handle_timeout(now).unwrap();
        server.handle_timeout(now).unwrap();
        let _ = client.handle_packet(&[]);
        let (mut up, mut down) = (Seen::default(), Seen::default());
        let pass = |packets: &mut Vec<Vec<u8>>, to: &mut dyn DtlsInstance| {
            for packet in std::mem::take(packets) {
                let _ = to.handle_packet(&packet);
            }
        };
        drain(&mut *client, &mut up);
        pass(&mut up.packets, &mut *server);
        drain(&mut *server, &mut down);
        let ours = std::mem::take(&mut down.packets);
        pass(&mut ours.clone(), &mut *client);
        drain(&mut *client, &mut up);
        // Its first answer is lost; ours reaches it twice.
        up.packets.clear();
        pass(&mut ours.clone(), &mut *client);
        pass(&mut ours.clone(), &mut *client);
        drain(&mut *client, &mut up);
        assert!(up.packets.len() > 1, "packed into {}", up.packets.len());
        pass(&mut up.packets, &mut *server);
        // And once more, as a later copy would.
        for _ in 0..3 {
            drain(&mut *server, &mut down);
            pass(&mut down.packets, &mut *client);
            drain(&mut *client, &mut up);
            pass(&mut up.packets, &mut *server);
            pass(&mut ours.clone(), &mut *client);
        }
        drain(&mut *server, &mut down);
        assert!(down.connected);
    }

    /// As in a call: we begin the handshake and the browser answers. Packets of either side are
    /// lost by chance, or all of them for a while.
    #[test]
    fn a_handshake_we_begin_is_through_soon_after_the_packets_are() {
        let mut rng = Rng::new(7);
        let mut lossy: Vec<u64> = (0..200)
            .map(|_| begun(|_| below(&mut rng, 10) < 3).unwrap_or(u64::MAX))
            .collect();
        lossy.sort_unstable();
        // With three packets in ten lost, all but a twentieth are through within 3 s.
        assert!(lossy[190] < 3_000, "p95 {} ms", lossy[190]);
        let silent = begun(|ms| ms < 2_000);
        assert!(
            silent.is_some_and(|ms| ms < 3_500),
            "the first 2 s: {silent:?}"
        );
    }

    /// How many ms it takes us to shake hands with str0m's own library, if within 30 s.
    fn begun(mut lose: impl FnMut(u64) -> bool) -> Option<u64> {
        let older = str0m::crypto::from_feature_flags().dtls_provider;
        let ours = provider().dtls_provider;
        let certificate = ours.generate_certificate().unwrap();
        let mut client = ours.new_dtls(&certificate).unwrap();
        let certificate = older.generate_certificate().unwrap();
        let mut server = older.new_dtls(&certificate).unwrap();
        let start = Instant::now();
        client.set_active(true);
        server.set_active(false);
        client.handle_timeout(start).unwrap();
        server.handle_timeout(start).unwrap();
        let _ = client.handle_packet(&[]);
        let (mut up, mut down) = (Seen::default(), Seen::default());
        (0..1500).map(|step| step * 20).find(|&ms| {
            let now = start + Duration::from_millis(ms);
            let _ = client.handle_timeout(now);
            let _ = server.handle_timeout(now);
            drain(&mut *client, &mut up);
            for packet in std::mem::take(&mut up.packets) {
                if !lose(ms) {
                    let _ = server.handle_packet(&packet);
                    drain(&mut *server, &mut down);
                }
            }
            drain(&mut *server, &mut down);
            for packet in std::mem::take(&mut down.packets) {
                if !lose(ms) {
                    let _ = client.handle_packet(&packet);
                    drain(&mut *client, &mut up);
                }
            }
            up.connected && down.connected
        })
    }

    #[test]
    fn damaged_handshakes_are_not_fatal() {
        let older = str0m::crypto::from_feature_flags().dtls_provider;
        let mut rng = Rng::new(1);
        for n in 0..400 {
            let client: &dyn DtlsProvider = if n % 2 == 0 { &Browser } else { older };
            handshake(client, |flight| {
                for packet in flight.iter_mut() {
                    for _ in 0..below(&mut rng, 4) {
                        let at = below(&mut rng, packet.len().max(1));
                        match below(&mut rng, 3) {
                            0 => packet.truncate(at.max(1)),
                            // Mostly in the headers, where lengths are.
                            1 => {
                                let at = at % 60;
                                if let Some(byte) = packet.get_mut(at) {
                                    *byte = below(&mut rng, 256) as u8;
                                }
                            }
                            _ => {
                                if let Some(byte) = packet.get_mut(at) {
                                    *byte ^= 1 << below(&mut rng, 8);
                                }
                            }
                        }
                    }
                }
            });
        }
    }
}
