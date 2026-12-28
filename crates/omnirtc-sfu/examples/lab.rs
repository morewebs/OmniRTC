//! A test bed for real browsers: the server, plain HTTP for signalling and the page, and between
//! each browser and the media port a relay that loses and throttles packets on request.
//!
//! `LAB_IP=<address browsers reach> cargo run --example lab`, then drive it with `lab/run.mjs`.
//! HTTP is on `LAB_PORT` (9300), media on the port after it, and one relay port per peer above.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use omnirtc_sfu::{Config, Event, Permissions, Server, TrackKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

const ROOM: &str = "lab";
/// A throttled direction holds this much, then drops what arrives. Mobile links hold seconds.
const QUEUE: Duration = Duration::from_millis(1_000);

/// One direction of one peer's link.
#[derive(Default, Clone, Copy)]
struct Shape {
    loss: f64,
    /// Bits per second, 0 for no limit.
    rate: u64,
    seed: u64,
    /// Added to every packet: the path's own length.
    delay: Duration,
}

#[derive(Default)]
struct Link {
    /// Up (from the browser) and down.
    shape: [Shape; 2],
    /// `(direction, ssrc, payload type)` -> packets and bytes offered, packets dropped.
    seen: BTreeMap<(usize, u32, u8), [u64; 3]>,
}

#[derive(Default)]
struct Lab {
    peers: HashMap<String, (u16, Arc<Mutex<Link>>)>,
    offers: HashMap<String, String>,
    /// No resends: offers to browsers do not name `nack`.
    no_nack: bool,
    /// The publisher's browser may not go below 900 kbit/s, so that what is measured on the way
    /// down does not depend on what it happened to believe about the way up.
    pin: bool,
}

type Shared = Arc<Mutex<Lab>>;

/// Carry packets one way, losing and delaying them as the link says.
fn carry(
    link: Arc<Mutex<Link>>,
    direction: usize,
    socket: Arc<UdpSocket>,
    to: Option<SocketAddr>,
) -> mpsc::UnboundedSender<Vec<u8>> {
    let (queue, mut waiting) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((at, packet)) = waiting.recv().await {
            // The timer is only as fine as a millisecond: a free link must not bunch packets.
            if at > Instant::now() {
                sleep_until(at).await;
            }
            let _ = match to {
                Some(to) => socket.send_to(&packet, to).await,
                None => socket.send(&packet).await,
            };
        }
    });
    let (entry, mut arriving) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        let mut free = Instant::now();
        let (mut random, mut seeded) = (1u64, u64::MAX);
        while let Some(packet) = arriving.recv().await {
            let now = Instant::now();
            let at = {
                let mut link = link.lock().unwrap();
                let shape = link.shape[direction];
                if seeded != shape.seed {
                    seeded = shape.seed;
                    random = (seeded + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                }
                // RTP only: connectivity checks, DTLS and RTCP are left alone.
                let rtp = packet.len() > 12
                    && (128..192).contains(&packet[0])
                    && !(64..96).contains(&(packet[1] & 0x7f));
                let mut dropped = false;
                if rtp {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    dropped = ((random >> 11) as f64 / (1u64 << 53) as f64) < shape.loss;
                }
                let mut at = now;
                if shape.rate > 0 && !dropped {
                    let start = free.max(now);
                    dropped = start - now > QUEUE;
                    if !dropped {
                        free = start
                            + Duration::from_secs_f64(
                                packet.len() as f64 * 8.0 / shape.rate as f64,
                            );
                        at = free;
                    }
                }
                if rtp {
                    let ssrc = u32::from_be_bytes(packet[8..12].try_into().unwrap());
                    let count = link
                        .seen
                        .entry((direction, ssrc, packet[1] & 0x7f))
                        .or_default();
                    count[0] += 1;
                    count[1] += packet.len() as u64;
                    count[2] += u64::from(dropped);
                }
                (!dropped).then_some(at + shape.delay)
            };
            if let Some(at) = at {
                let _ = queue.send((at, packet));
            }
        }
    });
    entry
}

/// The relay of one peer: each address the browser sends from gets its own socket to the server.
async fn relay(listen: Arc<UdpSocket>, server: SocketAddr, link: Arc<Mutex<Link>>) {
    let mut routes: HashMap<SocketAddr, mpsc::UnboundedSender<Vec<u8>>> = HashMap::new();
    let mut buf = vec![0u8; 65_535];
    loop {
        let Ok((n, from)) = listen.recv_from(&mut buf).await else {
            continue;
        };
        if let Entry::Vacant(route) = routes.entry(from) {
            let upstream = Arc::new(UdpSocket::bind("0.0.0.0:0").await.unwrap());
            upstream.connect(server).await.unwrap();
            let up = carry(link.clone(), 0, upstream.clone(), None);
            let down = carry(link.clone(), 1, listen.clone(), Some(from));
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65_535];
                while let Ok(n) = upstream.recv(&mut buf).await {
                    let _ = down.send(buf[..n].to_vec());
                }
            });
            route.insert(up);
        }
        let _ = routes[&from].send(buf[..n].to_vec());
    }
}

/// `a=rtcp-fb:<pt> nack` lines taken out; `nack pli` stays.
fn without_nack(sdp: &str) -> String {
    sdp.split_inclusive('\n')
        .filter(|line| !(line.starts_with("a=rtcp-fb:") && line.trim_end().ends_with(" nack")))
        .collect()
}

struct App {
    server: Arc<Server>,
    lab: Shared,
    ip: IpAddr,
    media: u16,
}

impl App {
    /// The description as the browser should see it: the server reached through its relay.
    fn through_relay(&self, sdp: &str, port: u16) -> String {
        sdp.replace(
            &format!(" {} typ host", self.media),
            &format!(" {port} typ host"),
        )
    }

    async fn answer(&self, path: &str, query: &HashMap<&str, &str>, body: &str) -> Option<String> {
        let get = |key: &str| query.get(key).copied().unwrap_or("");
        let number = |key: &str| get(key).parse::<f64>().unwrap_or(0.0);
        let peer = get("peer").to_string();
        let port = || self.lab.lock().unwrap().peers.get(&peer).map(|p| p.0);
        let result = match path {
            "/join" => {
                let known = port();
                let port = match known {
                    Some(port) => port,
                    None => {
                        let port = self.media + 1 + self.lab.lock().unwrap().peers.len() as u16;
                        let listen = Arc::new(UdpSocket::bind(("0.0.0.0", port)).await.ok()?);
                        let link = Arc::new(Mutex::new(Link::default()));
                        let server = SocketAddr::new(self.ip, self.media);
                        tokio::spawn(relay(listen, server, link.clone()));
                        self.lab
                            .lock()
                            .unwrap()
                            .peers
                            .insert(peer.clone(), (port, link));
                        port
                    }
                };
                self.server
                    .join_peer(ROOM, &peer, Permissions::all(), false, true)
                    .await
                    .map(|()| port.to_string())
            }
            "/screen" => {
                self.server.mark_screen(ROOM, &peer, get("mid"));
                Ok(String::new())
            }
            "/offer" => {
                let port = port()?;
                self.server
                    .accept_offer(ROOM, &peer, body)
                    .await
                    .map(|sdp| {
                        let sdp = self.through_relay(&sdp, port);
                        if !self.lab.lock().unwrap().pin {
                            return sdp;
                        }
                        sdp.replace(
                            "a=rtpmap:96 VP8/90000\r\n",
                            "a=rtpmap:96 VP8/90000\r\na=fmtp:96 x-google-min-bitrate=900\r\n",
                        )
                    })
            }
            "/answer" => self
                .server
                .accept_answer(ROOM, &peer, body)
                .await
                .map(|()| String::new()),
            "/subscribe" => self
                .server
                .subscribe(ROOM, &peer)
                .await
                .map(|()| String::new()),
            "/poll" => Ok(self
                .lab
                .lock()
                .unwrap()
                .offers
                .remove(&peer)
                .unwrap_or_default()),
            // Settings for the whole lab, before anyone joins.
            "/set" => {
                self.server.set_video_parity(get("parity") == "1");
                let mut lab = self.lab.lock().unwrap();
                lab.no_nack = get("nack") == "0";
                lab.pin = get("pin") == "1";
                Ok(String::new())
            }
            "/shape" => {
                let lab = self.lab.lock().unwrap();
                let mut link = lab.peers.get(&peer)?.1.lock().unwrap();
                let direction = usize::from(get("dir") == "down");
                link.shape[direction] = Shape {
                    loss: number("loss"),
                    rate: number("rate") as u64,
                    seed: number("seed") as u64,
                    delay: Duration::from_millis(number("delay") as u64),
                };
                Ok(String::new())
            }
            "/counts" => {
                let lab = self.lab.lock().unwrap();
                let link = lab.peers.get(&peer)?.1.lock().unwrap();
                Ok(link
                    .seen
                    .iter()
                    .map(|((d, ssrc, pt), c)| {
                        format!("{d} {ssrc} {pt} {} {} {}\n", c[0], c[1], c[2])
                    })
                    .collect())
            }
            "/metrics" => Ok(format!("{:?}", self.server.peer_metrics(ROOM, &peer).await)),
            "/reset" => {
                self.server.remove_room(ROOM);
                let mut lab = self.lab.lock().unwrap();
                lab.offers.clear();
                for (_, link) in lab.peers.values() {
                    *link.lock().unwrap() = Link::default();
                }
                Ok(String::new())
            }
            _ => return None,
        };
        Some(result.unwrap_or_else(|error| format!("error: {error}")))
    }
}

async fn serve(app: Arc<App>, mut stream: TcpStream) -> std::io::Result<()> {
    let mut data = Vec::new();
    let mut buf = [0u8; 8_192];
    let (head, body) = loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
        let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_string();
        let length = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            break (
                head,
                String::from_utf8_lossy(&data[end + 4..end + 4 + length]).to_string(),
            );
        }
    };
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let query: HashMap<&str, &str> = query.split('&').filter_map(|p| p.split_once('=')).collect();
    let root = env!("CARGO_MANIFEST_DIR");
    let file = match path {
        "/" => Some(format!("{root}/examples/lab/page.html")),
        _ if path.contains("..") => None,
        _ => path.strip_prefix("/client/").map(|p| {
            // Another copy of the client can be tried against this server.
            let client = std::env::var("LAB_CLIENT")
                .unwrap_or_else(|_| format!("{root}/../../packages/client/src"));
            format!("{client}/{p}")
        }),
    };
    let (status, kind, content) = match file {
        Some(file) => match std::fs::read(&file) {
            Ok(content) if file.ends_with(".html") => ("200 OK", "text/html", content),
            Ok(content) => ("200 OK", "text/javascript", content),
            Err(_) => ("404 Not Found", "text/plain", Vec::new()),
        },
        None => match app.answer(path, &query, &body).await {
            Some(text) => ("200 OK", "text/plain", text.into_bytes()),
            None => ("404 Not Found", "text/plain", Vec::new()),
        },
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        content.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&content).await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ip: IpAddr = std::env::var("LAB_IP")?.parse()?;
    let port: u16 = std::env::var("LAB_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(9300);
    let (server, mut events) = Server::start(Config {
        public_ip: ip,
        udp_bind: SocketAddr::from(([0, 0, 0, 0], port + 1)),
        tcp_bind: None,
    })
    .await?;
    let app = Arc::new(App {
        server,
        lab: Shared::default(),
        ip,
        media: port + 1,
    });

    let offers = app.clone();
    tokio::spawn(async move {
        while let Some((_, event)) = events.recv().await {
            let Event::SubscriptionOffer { peer, sdp, tracks } = event else {
                continue;
            };
            let tracks: Vec<String> = tracks
                .iter()
                .map(|t| {
                    let kind = match t.kind {
                        TrackKind::Audio => "audio",
                        TrackKind::Camera => "video",
                        TrackKind::Screen => "screen_share",
                    };
                    format!("{},{},{kind}", t.mid, t.peer)
                })
                .collect();
            let relay = offers.lab.lock().unwrap().peers.get(&peer).map(|p| p.0);
            let Some(relay) = relay else { continue };
            let mut sdp = offers.through_relay(&sdp, relay);
            let mut lab = offers.lab.lock().unwrap();
            if lab.no_nack {
                sdp = without_nack(&sdp);
            }
            lab.offers
                .insert(peer, format!("{}\n{sdp}", tracks.join(";")));
        }
    });

    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    println!("lab ready on http://127.0.0.1:{port}");
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve(app.clone(), stream));
    }
}
