//! Sockets and time for [`Room`]s: one UDP port shared by every peer, optional passive ICE-TCP
//! (RFC 4571 framing), and a short tick that releases paced packets.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use omnirtc_core::path::parse_binding_request;
use str0m::net::Protocol;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;

use crate::room::{Out, Room};
use crate::{Error, Event, PeerMetrics, Permissions, Result};

/// How often paced packets and timers are looked at.
const TICK: Duration = Duration::from_millis(5);
/// A pause between two ticks that is worth reporting.
const STALL: Duration = Duration::from_millis(120);

/// A TCP connection that has passed no connectivity check in this long is closed: a client sends
/// its first at once.
const CHECK_WITHIN: Duration = Duration::from_secs(10);
/// The largest packet looked at. A browser sends none above 1500 bytes, and one frame over TCP
/// could otherwise hold thousands of reports to work through.
const MAX_PACKET: usize = 2_000;
/// How many connections may be waiting to pass one, in all and from one address. Many people can
/// share a public address, and each waits only until its first check.
const UNCHECKED: usize = 1_024;
const UNCHECKED_PER_ADDRESS: usize = 512;
/// The wait after a failed accept: out of file descriptors it fails again at once, without end.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// TCP connections that have passed no check yet, counted by the address they come from.
#[derive(Default)]
struct Unchecked(Mutex<HashMap<IpAddr, usize>>);

impl Unchecked {
    /// Count one more, unless there are too many already.
    fn admit(&self, from: IpAddr) -> bool {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.values().sum::<usize>() >= UNCHECKED
            || waiting
                .get(&from)
                .is_some_and(|&n| n >= UNCHECKED_PER_ADDRESS)
        {
            return false;
        }
        *waiting.entry(from).or_default() += 1;
        true
    }

    /// One of them passed its check, or closed.
    fn release(&self, from: IpAddr) {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = waiting.get_mut(&from) {
            *n -= 1;
            if *n == 0 {
                waiting.remove(&from);
            }
        }
    }
}

/// One RFC 4571 frame. `None` when the connection is over.
async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Option<Vec<u8>> {
    let mut len = [0u8; 2];
    reader.read_exact(&mut len).await.ok()?;
    let mut frame = vec![0u8; usize::from(u16::from_be_bytes(len))];
    reader.read_exact(&mut frame).await.ok()?;
    Some(frame)
}

/// Threads that do nothing but media.
const MEDIA_THREADS: usize = 2;

/// Rooms are locked for microseconds at a time and never across an await, so this is an ordinary
/// lock: an async one hands itself to waiting tasks, and waits with them if their thread is busy.
fn write(room: &RwLock<Room>) -> RwLockWriteGuard<'_, Room> {
    room.write().unwrap_or_else(PoisonError::into_inner)
}

fn read(room: &RwLock<Room>) -> RwLockReadGuard<'_, Room> {
    room.read().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone)]
pub struct Config {
    /// The address clients are told to reach.
    pub public_ip: IpAddr,
    pub udp_bind: SocketAddr,
    pub tcp_bind: Option<SocketAddr>,
}

/// (room, peer). Looked up for every datagram, so it is shared rather than copied.
type Member = Arc<(String, String)>;

/// One RFC 4571 frame, in a single write: without delay on the socket, a length written on its
/// own leaves as a packet of its own.
async fn write_frame(writer: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> std::io::Result<()> {
    let Ok(len) = u16::try_from(packet.len()) else {
        return Ok(());
    };
    writer
        .write_all(&[&len.to_be_bytes()[..], packet].concat())
        .await
}

pub struct Server {
    public_ip: IpAddr,
    pub bound_udp_addr: SocketAddr,
    pub bound_tcp_addr: Option<SocketAddr>,
    udp: Arc<UdpSocket>,
    rooms: DashMap<String, Arc<RwLock<Room>>>,
    /// Our username fragment -> (room, peer), for connectivity checks from any address.
    ufrags: DashMap<String, Member>,
    /// Where verified media comes from. TCP and UDP number their ports apart.
    addresses: DashMap<(Protocol, SocketAddr), Member>,
    tcp_sinks: DashMap<SocketAddr, mpsc::Sender<Vec<u8>>>,
    unchecked: Unchecked,
    events: mpsc::UnboundedSender<(String, Event)>,
    /// Emergency repair for every room, including those made later.
    emergency: AtomicBool,
    video_parity: AtomicBool,
}

impl Server {
    /// Bind and start serving. Events arrive on the receiver as `(room, event)`.
    ///
    /// Media runs on threads of its own for the life of the process, so that whatever else the
    /// application does on its runtime cannot make everybody's sound stop.
    pub async fn start(
        config: Config,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<(String, Event)>)> {
        let failed = |e: String| Error::Config(format!("failed to start media threads: {e}"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(MEDIA_THREADS)
            .thread_name("media")
            .enable_all()
            .build()
            .map_err(|e| failed(e.to_string()))?;
        let started = runtime.spawn(Self::serve(config));
        // Dropping a runtime ends its tasks, and is not allowed in async code.
        std::mem::forget(runtime);
        started.await.map_err(|e| failed(e.to_string()))?
    }

    async fn serve(
        config: Config,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<(String, Event)>)> {
        crate::peer::certificate();
        let bind = |e: std::io::Error| Error::Config(format!("failed to bind media port: {e}"));
        let udp = Arc::new(UdpSocket::bind(config.udp_bind).await.map_err(bind)?);
        let bound_udp_addr = udp.local_addr().map_err(bind)?;
        let listener = match config.tcp_bind {
            Some(addr) => Some(TcpListener::bind(addr).await.map_err(bind)?),
            None => None,
        };
        let bound_tcp_addr = listener.as_ref().and_then(|l| l.local_addr().ok());
        let (events, receiver) = mpsc::unbounded_channel();
        let server = Arc::new(Server {
            public_ip: config.public_ip,
            bound_udp_addr,
            bound_tcp_addr,
            udp: udp.clone(),
            rooms: DashMap::new(),
            ufrags: DashMap::new(),
            addresses: DashMap::new(),
            tcp_sinks: DashMap::new(),
            unchecked: Unchecked::default(),
            events,
            emergency: AtomicBool::new(false),
            video_parity: AtomicBool::new(false),
        });

        let this = server.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65_535];
            loop {
                match udp.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        this.dispatch(Protocol::Udp, from, this.bound_udp_addr, &buf[..n])
                            .await
                    }
                    Err(error) => tracing::warn!(%error, "media UDP receive failed"),
                }
            }
        });

        if let (Some(listener), Some(local)) = (listener, bound_tcp_addr) {
            let this = server.clone();
            tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((stream, from)) => {
                            if !this.unchecked.admit(from.ip()) {
                                continue;
                            }
                            let _ = stream.set_nodelay(true);
                            tokio::spawn(this.clone().serve_tcp(stream, from, local));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "media TCP accept failed");
                            tokio::time::sleep(ACCEPT_PAUSE).await;
                        }
                    }
                }
            });
        }

        let this = server.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(TICK);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last = Instant::now();
            loop {
                ticker.tick().await;
                // Every listener hears a gap this long, so say when the machine causes one.
                let gap = last.elapsed();
                if gap > STALL {
                    tracing::warn!(ms = gap.as_millis() as u64, "media stalled");
                }
                last = Instant::now();
                let rooms: Vec<_> = this
                    .rooms
                    .iter()
                    .map(|e| (e.key().clone(), e.value().clone()))
                    .collect();
                for (key, room) in rooms {
                    this.run(&key, &room, |room, out| {
                        room.tick(Instant::now(), out);
                        Ok(())
                    })
                    .await
                    .unwrap_or_else(|error| tracing::warn!(%error, "media room tick failed"));
                }
            }
        });

        tracing::info!(udp = %bound_udp_addr, tcp = ?bound_tcp_addr, "media transport listening");
        Ok((server, receiver))
    }

    /// Change a room and send what that produced. A panic costs that room, not the others.
    async fn run<T>(
        &self,
        key: &str,
        room: &RwLock<Room>,
        change: impl FnOnce(&mut Room, &mut Out) -> Result<T>,
    ) -> Result<T> {
        let mut out = Out::default();
        let result = {
            let mut guard = write(room);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                change(&mut guard, &mut out)
            }))
        };
        let Ok(result) = result else {
            tracing::error!("isolated panic in a media room; removing it");
            self.remove_room(key);
            return Err(Error::Media("media room failed".into()));
        };
        for datagram in out.datagrams {
            match datagram.protocol {
                Protocol::Udp => {
                    let _ = self
                        .udp
                        .send_to(&datagram.payload, datagram.destination)
                        .await;
                }
                Protocol::Tcp => {
                    if let Some(sink) = self.tcp_sinks.get(&datagram.destination) {
                        let _ = sink.try_send(datagram.payload);
                    }
                }
                _ => {}
            }
        }
        for event in out.events {
            let _ = self.events.send((key.to_string(), event));
        }
        result
    }

    fn room(&self, key: &str) -> Result<Arc<RwLock<Room>>> {
        self.rooms
            .get(key)
            .map(|r| r.value().clone())
            .ok_or_else(|| Error::NotFound("media room not active".into()))
    }

    fn ensure_room(&self, key: &str, pause_cameras: bool) -> Arc<RwLock<Room>> {
        self.rooms
            .entry(key.to_string())
            .or_insert_with(|| {
                let udp = SocketAddr::new(self.public_ip, self.bound_udp_addr.port());
                let tcp = self
                    .bound_tcp_addr
                    .map(|t| SocketAddr::new(self.public_ip, t.port()));
                let mut room = Room::new(udp, tcp, pause_cameras);
                room.set_video_parity(self.video_parity.load(Ordering::Relaxed));
                room.emergency_everywhere = self.emergency.load(Ordering::SeqCst);
                Arc::new(RwLock::new(room))
            })
            .value()
            .clone()
    }

    /// Emergency repair in every room, now and later: see [`Room::set_emergency_repair`].
    /// Turning it off leaves on the rooms that had it turned on for themselves.
    pub fn set_emergency_repair(&self, on: bool) {
        self.emergency.store(on, Ordering::SeqCst);
        for room in self.rooms.iter() {
            let mut room = write(room.value());
            room.emergency_everywhere = on;
            room.apply_emergency();
        }
    }

    /// Emergency repair in one active room, until it is turned off or the room is removed.
    pub fn set_room_emergency_repair(&self, key: &str, on: bool) -> Result<()> {
        write(&*self.room(key)?).set_emergency_repair(on);
        Ok(())
    }

    /// [`Room::set_video_parity`] for every room, now and later.
    pub fn set_video_parity(&self, on: bool) {
        self.video_parity.store(on, Ordering::Relaxed);
        for room in &self.rooms {
            write(&room).set_video_parity(on);
        }
    }

    pub fn has_room(&self, key: &str) -> bool {
        self.rooms.contains_key(key)
    }

    pub fn remove_room(&self, key: &str) {
        self.rooms.remove(key);
        self.ufrags.retain(|_, member| member.0 != key);
        self.addresses.retain(|_, member| member.0 != key);
    }

    fn forget(&self, key: &str, peer: &str) {
        let other = |member: &mut Member| !(member.0 == key && member.1 == peer);
        self.ufrags.retain(|_, member| other(member));
        self.addresses.retain(|_, member| other(member));
    }

    /// Add a peer, replacing any earlier connection of the same id.
    pub async fn join_peer(
        &self,
        key: &str,
        peer: &str,
        permissions: Permissions,
        spotlight: bool,
        pause_cameras: bool,
    ) -> Result<()> {
        let room = self.ensure_room(key, pause_cameras);
        let mut room = write(&room);
        self.forget(key, peer);
        let ufrag = room.add_peer(peer, permissions, spotlight, Instant::now())?;
        self.ufrags
            .insert(ufrag, Arc::new((key.to_string(), peer.to_string())));
        Ok(())
    }

    pub async fn leave_peer(&self, key: &str, peer: &str) {
        if let Ok(room) = self.room(key) {
            write(&room).remove_peer(peer);
            self.forget(key, peer);
        }
    }

    pub async fn has_peer(&self, key: &str, peer: &str) -> bool {
        match self.room(key) {
            Ok(room) => read(&room).has_peer(peer),
            Err(_) => false,
        }
    }

    pub async fn peer_metrics(&self, key: &str, peer: &str) -> Option<PeerMetrics> {
        read(&*self.room(key).ok()?).metrics(peer)
    }

    /// `(room, peer, measurements)` for everyone.
    pub async fn all_metrics(&self) -> Vec<(String, String, PeerMetrics)> {
        let rooms: Vec<_> = self
            .rooms
            .iter()
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect();
        let mut out = Vec::new();
        for (key, room) in rooms {
            out.extend(
                read(&room)
                    .all_metrics()
                    .map(|(peer, m)| (key.clone(), peer.clone(), m)),
            );
        }
        out
    }

    pub async fn set_spotlight(&self, key: &str, peer: &str, spotlight: bool) {
        if let Ok(room) = self.room(key) {
            write(&room).set_spotlight(peer, spotlight);
        }
    }

    /// The peer's video on this mid is a shared screen, not a camera.
    pub fn mark_screen(&self, key: &str, peer: &str, mid: &str) {
        if let Ok(room) = self.room(key) {
            write(&room).mark_screen_share_mid(peer, mid);
        }
    }

    pub async fn set_permissions(&self, key: &str, peer: &str, permissions: Permissions) {
        if let Ok(room) = self.room(key) {
            write(&room).set_permissions(peer, permissions);
        }
    }

    pub async fn accept_offer(&self, key: &str, peer: &str, sdp: &str) -> Result<String> {
        let room = self.room(key)?;
        self.run(key, &room, |room, out| {
            let answer = room.accept_offer(peer, sdp)?;
            room.drive(vec![peer.to_string()], Instant::now(), out);
            Ok(answer)
        })
        .await
    }

    pub async fn accept_answer(&self, key: &str, peer: &str, sdp: &str) -> Result<()> {
        let room = self.room(key)?;
        self.run(key, &room, |room, out| {
            room.accept_answer(peer, sdp, Instant::now())?;
            room.drive(vec![peer.to_string()], Instant::now(), out);
            Ok(())
        })
        .await
    }

    pub async fn add_ice_candidate(&self, key: &str, peer: &str, candidate: &str) -> Result<()> {
        let room = self.room(key)?;
        self.run(key, &room, |room, out| {
            room.add_ice_candidate(peer, candidate)?;
            room.drive(vec![peer.to_string()], Instant::now(), out);
            Ok(())
        })
        .await
    }

    pub async fn subscribe(&self, key: &str, peer: &str) -> Result<()> {
        let room = self.room(key)?;
        self.run(key, &room, |room, out| {
            room.subscribe(peer)?;
            room.drive(vec![peer.to_string()], Instant::now(), out);
            Ok(())
        })
        .await
    }

    /// Keep a peer's media across a new signalling connection. `ufrag` is the ICE username
    /// fragment of that connection's first offer. `false` if there is none to keep.
    pub async fn resume(&self, key: &str, peer: &str, ufrag: &str) -> bool {
        let Ok(room) = self.room(key) else {
            return false;
        };
        self.run(key, &room, |room, out| {
            Ok(room
                .resume(peer, ufrag)
                .map(|offer| out.events.extend(offer))
                .is_some())
        })
        .await
        .unwrap_or(false)
    }

    async fn serve_tcp(self: Arc<Self>, stream: TcpStream, from: SocketAddr, local: SocketAddr) {
        let (mut reader, mut writer) = stream.into_split();
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(512);
        self.tcp_sinks.insert(from, tx);
        let writing = tokio::spawn(async move {
            while let Some(packet) = rx.recv().await {
                if write_frame(&mut writer, &packet).await.is_err() {
                    break;
                }
            }
        });
        let deadline = tokio::time::Instant::now() + CHECK_WITHIN;
        let mut checked = false;
        // The deadline is looked at by itself too: frames that are always ready never time out.
        while checked || tokio::time::Instant::now() < deadline {
            let frame = read_frame(&mut reader);
            let frame = match checked {
                true => frame.await,
                false => tokio::time::timeout_at(deadline, frame)
                    .await
                    .ok()
                    .flatten(),
            };
            let Some(frame) = frame else { break };
            self.dispatch(Protocol::Tcp, from, local, &frame).await;
            if !checked && self.addresses.contains_key(&(Protocol::Tcp, from)) {
                checked = true;
                self.unchecked.release(from.ip());
            }
        }
        if !checked {
            self.unchecked.release(from.ip());
        }
        self.tcp_sinks.remove(&from);
        // Nothing can be sent there again, and every reconnection comes from a new port.
        self.addresses.remove(&(Protocol::Tcp, from));
        writing.abort();
    }

    async fn dispatch(&self, protocol: Protocol, from: SocketAddr, local: SocketAddr, data: &[u8]) {
        if data.len() > MAX_PACKET {
            return;
        }
        // A check names its peer, wherever it comes from; other packets are known by address.
        let target = match parse_binding_request(data) {
            Some(check) => self
                .ufrags
                .get(check.local_ufrag)
                .map(|e| e.value().clone()),
            None => self
                .addresses
                .get(&(protocol, from))
                .map(|e| e.value().clone()),
        };
        let Some(member) = target else { return };
        let (key, peer) = &*member;
        let Ok(room) = self.room(key) else { return };
        let destination = SocketAddr::new(self.public_ip, local.port());
        let result = self
            .run(key, &room, |room, out| {
                room.receive(peer, protocol, from, destination, data, Instant::now(), out)
            })
            .await;
        match result {
            Ok(true) => {
                self.addresses.insert((protocol, from), member.clone());
            }
            Ok(false) => {}
            // No ids or addresses in logs.
            Err(error) => tracing::warn!(%error, "media packet was rejected"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use super::*;

    /// Keeps each write apart, as a socket without delay would send it.
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl AsyncWrite for Writes {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.0.push(buf.to_vec());
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_tcp_frame_leaves_in_one_write() {
        let mut writes = Writes::default();
        write_frame(&mut writes, &[7, 8, 9]).await.unwrap();
        write_frame(&mut writes, &vec![0; 70_000]).await.unwrap();
        assert_eq!(writes.0, [vec![0, 3, 7, 8, 9]]);
    }
    #[test]
    fn connections_that_passed_no_check_are_limited_in_all_and_per_address() {
        let waiting = Unchecked::default();
        let address = |n: u8| IpAddr::from([198, 51, 100, n]);
        let admitted = |n| (0..2_000).filter(|_| waiting.admit(address(n))).count();
        assert_eq!(admitted(1), UNCHECKED_PER_ADDRESS);
        assert_eq!(admitted(2), UNCHECKED - UNCHECKED_PER_ADDRESS);
        assert_eq!(admitted(3), 0);
        waiting.release(address(1));
        assert_eq!(admitted(3), 1);
    }

    #[tokio::test]
    async fn a_tcp_connection_that_proves_nothing_is_closed() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (server, _events) = Server::start(Config {
            public_ip: loopback.ip(),
            udp_bind: loopback,
            tcp_bind: Some(loopback),
        })
        .await
        .unwrap();
        let mut tcp = TcpStream::connect(server.bound_tcp_addr.unwrap())
            .await
            .unwrap();
        let mut byte = [0u8; 1];
        let closed = tokio::time::timeout(CHECK_WITHIN * 2, tcp.read(&mut byte)).await;
        assert_eq!(closed.expect("still open").unwrap(), 0);
    }

    #[tokio::test]
    async fn closing_tcp_keeps_the_udp_peer_on_the_same_address() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (server, _events) = Server::start(Config {
            public_ip: loopback.ip(),
            udp_bind: loopback,
            tcp_bind: Some(loopback),
        })
        .await
        .unwrap();
        let tcp = TcpStream::connect(server.bound_tcp_addr.unwrap())
            .await
            .unwrap();
        let from = tcp.local_addr().unwrap();
        // TCP and UDP ports are numbered apart: someone else may be on this one over UDP.
        let member: Member = Arc::new(("room".into(), "peer".into()));
        server.addresses.insert((Protocol::Udp, from), member);
        let until = |wanted: bool| {
            let server = server.clone();
            async move {
                for _ in 0..5_000 {
                    if server.tcp_sinks.contains_key(&from) == wanted {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                panic!("the connection was not seen");
            }
        };
        until(true).await;
        drop(tcp);
        until(false).await;
        assert!(server.addresses.contains_key(&(Protocol::Udp, from)));
    }

    /// DTLS has no cookie exchange (see `dtls.rs`), so it must not hear from an address that
    /// has passed no connectivity check.
    #[tokio::test]
    async fn dtls_is_only_answered_to_an_address_that_passed_an_ice_check() {
        use str0m::change::SdpAnswer;
        use str0m::media::{Direction, MediaKind};
        use str0m::net::Receive;
        use str0m::{Candidate, Event as RtcEvent, IceConnectionState, Input, Output, Rtc};

        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (server, _events) = Server::start(Config {
            public_ip: loopback.ip(),
            udp_bind: loopback,
            tcp_bind: None,
        })
        .await
        .unwrap();
        server
            .join_peer("room", "peer", Permissions::all(), false, true)
            .await
            .unwrap();
        let socket = UdpSocket::bind(loopback).await.unwrap();
        let local = socket.local_addr().unwrap();
        let mut client = Rtc::builder().build(Instant::now());
        client.add_local_candidate(Candidate::host(local, Protocol::Udp).unwrap());
        let mut api = client.sdp_api();
        api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, pending) = api.apply().unwrap();
        let answer = server
            .accept_offer("room", "peer", &offer.to_sdp_string())
            .await
            .unwrap();
        let answer = SdpAnswer::from_sdp_string(&answer).unwrap();
        client.sdp_api().accept_answer(pending, answer).unwrap();

        // A ClientHello, as anybody could make one.
        let provider = crate::dtls::provider().dtls_provider;
        let certificate = provider.generate_certificate().unwrap();
        let mut stranger = provider.new_dtls(&certificate).unwrap();
        stranger.set_active(true);
        stranger.handle_timeout(Instant::now()).unwrap();
        let _ = stranger.handle_packet(&[]);
        let mut hello = Vec::new();
        let mut buf = vec![0u8; 2000];
        loop {
            match stranger.poll_output(&mut buf) {
                str0m::crypto::dtls::DtlsOutput::Packet(packet) => hello.push(packet.to_vec()),
                str0m::crypto::dtls::DtlsOutput::Timeout(_) => break,
                _ => {}
            }
        }
        assert!(!hello.is_empty());
        let elsewhere = UdpSocket::bind(loopback).await.unwrap();

        let dtls = |packet: &[u8]| packet.first().is_some_and(|b| (20..64).contains(b));
        let deadline = Instant::now() + Duration::from_secs(10);
        // The client's own handshake waits until the stranger has had its turn.
        let mut held = Vec::new();
        let mut tried = false;
        let mut connected = false;
        let mut data = vec![0u8; 2000];
        while !connected {
            assert!(Instant::now() < deadline, "never connected");
            match client.poll_output().unwrap() {
                Output::Transmit(t) if !tried && dtls(&t.contents) => {
                    held.push((t.contents.to_vec(), t.destination));
                }
                Output::Transmit(t) => {
                    socket.send_to(&t.contents, t.destination).await.unwrap();
                }
                Output::Event(RtcEvent::Connected) => connected = true,
                Output::Event(RtcEvent::IceConnectionStateChange(
                    IceConnectionState::Connected | IceConnectionState::Completed,
                )) if !tried => {
                    for packet in &hello {
                        elsewhere
                            .send_to(packet, server.bound_udp_addr)
                            .await
                            .unwrap();
                    }
                    let until = tokio::time::Instant::now() + Duration::from_millis(500);
                    while let Ok(received) =
                        tokio::time::timeout_at(until, socket.recv_from(&mut data)).await
                    {
                        let (n, _) = received.unwrap();
                        assert!(!dtls(&data[..n]), "DTLS answered on the checked path");
                    }
                    let mut other = [0u8; 2000];
                    assert!(elsewhere.try_recv_from(&mut other).is_err());
                    tried = true;
                    for (packet, to) in held.drain(..) {
                        socket.send_to(&packet, to).await.unwrap();
                    }
                }
                Output::Event(_) => {}
                Output::Timeout(at) => {
                    let wait = at
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20));
                    match tokio::time::timeout(wait, socket.recv_from(&mut data)).await {
                        Ok(received) => {
                            let (n, from) = received.unwrap();
                            let receive =
                                Receive::new(Protocol::Udp, from, local, &data[..n]).unwrap();
                            client
                                .handle_input(Input::Receive(Instant::now(), receive))
                                .unwrap();
                        }
                        Err(_) => client.handle_input(Input::Timeout(Instant::now())).unwrap(),
                    }
                }
            }
        }
        assert!(tried);
    }
}
