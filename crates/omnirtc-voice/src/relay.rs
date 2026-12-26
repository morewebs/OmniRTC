//! Who gets voice packets outside the media path. One [`Room`] per group of people who may
//! hear each other. Permissions are the caller's: check them before [`Room::publish`].

use std::collections::HashMap;
use std::time::Instant;

use crate::{Limiter, packet};

/// 30 kB/s: well above one protected voice stream.
const RATE: u32 = 30_000;

struct Member {
    wants: bool,
    limiter: Limiter,
}

#[derive(Default)]
pub struct Room {
    members: HashMap<String, Member>,
}

impl Room {
    pub fn join(&mut self, id: &str) {
        self.members.insert(
            id.to_string(),
            Member {
                wants: false,
                limiter: Limiter::new(RATE),
            },
        );
    }

    pub fn leave(&mut self, id: &str) {
        self.members.remove(id);
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub fn set_wants(&mut self, id: &str, wants: bool) {
        if let Some(member) = self.members.get_mut(id) {
            member.wants = wants;
        }
    }

    /// Whether `id` should send its packets here: somebody else is asking.
    pub fn should_send(&self, id: &str) -> bool {
        self.members.iter().any(|(other, m)| other != id && m.wants)
    }

    /// The members to forward `data` to: those who asked, or everyone when the sender asked too,
    /// since its own media path is then down. Empty when it is not a voice packet or over the limit.
    pub fn publish(&mut self, from: &str, data: &[u8], now: Instant) -> Vec<String> {
        let Some(sender) = self.members.get_mut(from) else {
            return Vec::new();
        };
        if packet::inspect(data).is_none() || !sender.limiter.allow(data.len(), now) {
            return Vec::new();
        }
        let all = sender.wants;
        let listeners = self
            .members
            .iter()
            .filter(|(id, m)| *id != from && (all || m.wants));
        listeners.map(|(id, _)| id.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: [u8; 13] = [0x4B, 0x41, 0x07, 1, 2, 3, 0xF7, 0, 0, 0, 0, 0, 0];

    #[test]
    fn forwards_only_to_those_who_ask() {
        let mut room = Room::default();
        for id in ["a", "b", "c"] {
            room.join(id);
        }
        let data = &[0x4B, 0x41, 0x05, 1, 2, 3, 0xF7, 0, 0, 0, 0];
        assert!(room.publish("a", data, Instant::now()).is_empty());
        room.set_wants("b", true);
        assert!(room.should_send("a") && !room.should_send("b"));
        assert_eq!(room.publish("a", data, Instant::now()), ["b"]);
        assert!(room.publish("a", &PACKET, Instant::now()).is_empty());
        assert!(room.publish("stranger", data, Instant::now()).is_empty());
        room.set_wants("a", true);
        assert_eq!(room.publish("a", data, Instant::now()).len(), 2);
    }
}
