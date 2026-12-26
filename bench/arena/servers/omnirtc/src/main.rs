//! One room on `omnirtc_sfu::Server`: `/ws` carries negotiation for the client's
//! `MediaConnection`, `/relay` the voice channel's fallback (packages/client/src/voice/relay.md).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use omnirtc_sfu::{Config, Event, Permissions, Server, TrackKind};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

const ROOM: &str = "arena";
type Sockets = Arc<Mutex<HashMap<String, UnboundedSender<Message>>>>;

#[derive(Default)]
struct Relay {
    sockets: HashMap<String, (UnboundedSender<Message>, bool)>,
}

impl Relay {
    fn text(&self, id: &str, value: Value) {
        if let Some((socket, _)) = self.sockets.get(id) {
            let _ = socket.send(Message::text(value.to_string()));
        }
    }

    /// Tell everyone whether somebody else wants their voice over the relay.
    fn announce(&self) {
        for id in self.sockets.keys() {
            let on = self.sockets.iter().any(|(other, (_, want))| other != id && *want);
            self.text(id, json!({"type": "send_relay", "on": on}));
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();
    let ip: IpAddr = std::env::var("ARENA_IP")?.parse()?;
    let port: u16 = std::env::var("ARENA_PORT")?.parse()?;
    let config = Config {
        public_ip: ip,
        udp_bind: SocketAddr::new(ip, 7882),
        tcp_bind: Some(SocketAddr::new(ip, 7881)),
    };
    let (server, mut events) = Server::start(config).await?;
    let sockets = Sockets::default();
    let relay = Arc::new(Mutex::new(Relay::default()));

    let out = sockets.clone();
    tokio::spawn(async move {
        while let Some((_, event)) = events.recv().await {
            let Event::SubscriptionOffer { peer, sdp, tracks } = event else {
                continue;
            };
            let tracks: Vec<Value> = tracks
                .iter()
                .map(|t| {
                    let kind = match t.kind {
                        TrackKind::Audio => "audio",
                        TrackKind::Camera => "camera",
                        TrackKind::Screen => "screen_share",
                    };
                    json!({"participant_id": t.peer, "mid": t.mid, "kind": kind})
                })
                .collect();
            if let Some(socket) = out.lock().unwrap().get(&peer) {
                let message = json!({"type": "offer", "sdp": sdp, "tracks": tracks});
                let _ = socket.send(Message::text(message.to_string()));
            }
        }
    });

    // What the server believes of each link, four times a second, for the arena's timelines.
    let traced = server.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_millis(250));
        loop {
            every.tick().await;
            let at = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis());
            for (_, peer, m) in traced.all_metrics().await {
                println!(
                    "TRACE {at} {peer} {} {} {} {} {} {} {}",
                    m.downlink_estimate_bps,
                    m.loss.unwrap_or(-1.0),
                    m.video_out_bps,
                    m.audio_out_bps,
                    m.video_in_bps,
                    m.resent_bytes,
                    m.parity_bytes,
                );
            }
        }
    });

    let listener = TcpListener::bind(SocketAddr::new(ip, port)).await?;
    println!("ready");
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(serve(stream, server.clone(), sockets.clone(), relay.clone()));
    }
}

async fn serve(stream: TcpStream, server: Arc<Server>, sockets: Sockets, relay: Arc<Mutex<Relay>>) {
    let _ = stream.set_nodelay(true);
    let mut uri = String::new();
    #[allow(clippy::result_large_err)]
    let note = |request: &Request, response: Response| {
        uri = request.uri().to_string();
        Ok(response)
    };
    let Ok(socket) = tokio_tungstenite::accept_hdr_async(stream, note).await else {
        return;
    };
    let (path, id) = uri.split_once("?id=").unwrap_or((&uri, ""));
    let (path, id) = (path.to_string(), id.to_string());
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = unbounded_channel::<Message>();
    tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            if sink.send(message).await.is_err() {
                break;
            }
        }
    });

    if path == "/relay" {
        relay.lock().unwrap().sockets.insert(id.clone(), (tx.clone(), false));
        relay.lock().unwrap().announce();
        while let Some(Ok(message)) = source.next().await {
            let mut relay = relay.lock().unwrap();
            match message {
                Message::Binary(packet) => {
                    let mut framed = vec![id.len() as u8];
                    framed.extend_from_slice(id.as_bytes());
                    framed.extend_from_slice(&packet);
                    for (other, (socket, want)) in &relay.sockets {
                        if *other != id && *want {
                            let _ = socket.send(Message::binary(framed.clone()));
                        }
                    }
                }
                Message::Text(text) => {
                    let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    match value["type"].as_str() {
                        Some("ping") => relay.text(&id, json!({"type": "pong"})),
                        Some("want") => {
                            if let Some(entry) = relay.sockets.get_mut(&id) {
                                entry.1 = value["relay"].as_bool().unwrap_or(false);
                            }
                            relay.announce();
                        }
                        Some("report") => {
                            let to = value["to"].as_str().unwrap_or_default().to_string();
                            value["from"] = json!(id);
                            relay.text(&to, value);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        return;
    }

    while let Some(Ok(message)) = source.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let sdp = value["sdp"].as_str().unwrap_or_default();
        let reply = |message: Value| {
            let _ = tx.send(Message::text(message.to_string()));
        };
        let result = match value["type"].as_str() {
            Some("ping") => {
                reply(json!({"type": "pong"}));
                Ok(())
            }
            Some("hello") => {
                sockets.lock().unwrap().insert(id.clone(), tx.clone());
                let kept = match value["ufrag"].as_str() {
                    Some(ufrag) => server.resume(ROOM, &id, ufrag).await,
                    None => false,
                };
                if kept {
                    reply(json!({"type": "resumed"}));
                    Ok(())
                } else {
                    let joined = server
                        .join_peer(ROOM, &id, Permissions::all(), false, true)
                        .await;
                    reply(json!({"type": "joined"}));
                    joined
                }
            }
            Some("screen") => {
                server.mark_screen(ROOM, &id, value["mid"].as_str().unwrap_or_default());
                Ok(())
            }
            Some("offer") => match server.accept_offer(ROOM, &id, sdp).await {
                Ok(answer) => {
                    reply(json!({"type": "answer", "sdp": answer}));
                    // Behind the answer in the queue, so the client has that first. Waiting for
                    // it to say 'subscribe' costs a round trip.
                    server.subscribe(ROOM, &id).await
                }
                Err(error) => Err(error),
            },
            Some("answer") => server.accept_answer(ROOM, &id, sdp).await,
            Some("subscribe") => server.subscribe(ROOM, &id).await,
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(%error, "negotiation");
        }
    }
}
