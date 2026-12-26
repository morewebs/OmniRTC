//! str0m's DTLS 1.2 without the cookie round trip, from a newer dimpl than it ships with.
//!
//! A DTLS cookie proves that the address a handshake comes from receives what is sent there.
//! Here nothing reaches DTLS before that address has passed an ICE connectivity check made with
//! the peer's password (see `Server::dispatch`), so the cookie added only a round trip.
//!
//! Not DTLS 1.3, though it would save a browser one more round trip. A browser takes its side of
//! a 1.3 handshake to be done once it has sent its last flight, and Chrome 159 was seen not to
//! send that flight again when it was lost: the server never connected, and the join hung.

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

type Start = fn(Arc<dimpl::Config>, dimpl::DtlsCertificate, Instant) -> dimpl::Dtls;

impl Instance {
    fn new(cert: &DtlsCert, start: Start) -> Result<Self, CryptoError> {
        let config = dimpl::Config::builder()
            .use_server_cookie(false)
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
            Some(dtls) => dtls.handle_packet(packet).map_err(failed),
            None => Ok(()),
        }
    }

    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        // Nothing to do until something else happens.
        let idle = || DtlsOutput::Timeout(Instant::now() + Duration::from_secs(86_400));
        let Some(dtls) = &mut self.dtls else {
            return idle();
        };
        match dtls.poll_output(buf) {
            dimpl::Output::Packet(packet) => DtlsOutput::Packet(packet),
            dimpl::Output::Timeout(at) => DtlsOutput::Timeout(at),
            dimpl::Output::Connected => DtlsOutput::Connected,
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
        let server = provider().dtls_provider;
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
