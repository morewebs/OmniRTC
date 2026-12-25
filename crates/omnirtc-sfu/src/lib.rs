//! Forwards each person's audio and video to everyone else in a room, using omnirtc-core for
//! every sending decision. str0m does ICE, DTLS, SRTP and SDP.
//!
//! [`Room`] is a state machine without sockets; [`Server`] drives rooms over one UDP port and
//! optional ICE-TCP.

thread_local! { pub static TR: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) }; }
#[macro_export]
macro_rules! tr { ($($a:tt)*) => { $crate::TR.with(|t| t.borrow_mut().push(format!($($a)*))) }; }
mod forward;
mod meter;
mod peer;
mod protect;
#[cfg(test)]
mod proving;
mod room;
mod server;
#[cfg(test)]
mod tests;
mod voices;

use std::fmt;

pub use forward::{Forward, Incoming, Outgoing};
pub use meter::Speaker;
pub use peer::PeerMetrics;
pub use room::{Datagram, Room};
pub use server::{Config, Server};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Audio,
    Camera,
    Screen,
}

/// What a peer may publish. Enforced on every packet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Permissions {
    pub audio: bool,
    pub video: bool,
    pub screen: bool,
}

impl Permissions {
    pub fn all() -> Self {
        Permissions {
            audio: true,
            video: true,
            screen: true,
        }
    }

    pub fn allows(&self, kind: TrackKind) -> bool {
        match kind {
            TrackKind::Audio => self.audio,
            TrackKind::Camera => self.video,
            TrackKind::Screen => self.screen,
        }
    }
}

/// A published track as one listener's connection carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub peer: String,
    pub mid: String,
    pub kind: TrackKind,
}

#[derive(Debug, Clone)]
pub enum Event {
    IceStateChanged {
        peer: String,
        connected: bool,
        state: &'static str,
        /// `udp` or `tcp`; empty before a path is known.
        protocol: &'static str,
    },
    /// The first media packet of a kind arriving from (`in`) or sent to (`out`) a peer.
    FirstMedia {
        peer: String,
        kind: TrackKind,
        direction: &'static str,
    },
    ActiveSpeakers {
        speakers: Vec<Speaker>,
    },
    /// A peer sent media it may not publish.
    Blocked {
        peer: String,
        kind: TrackKind,
    },
    /// Send this offer to the peer and pass its answer to [`Room::accept_answer`].
    SubscriptionOffer {
        peer: String,
        sdp: String,
        tracks: Vec<Track>,
    },
}

#[derive(Debug)]
pub enum Error {
    Config(String),
    NotFound(String),
    Media(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Config(m) | Error::NotFound(m) | Error::Media(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
