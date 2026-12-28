//! Following a peer to a new network path without waiting for signalling.
//!
//! An ICE-lite server only ever answers connectivity checks (RFC 8445, section 2.5). After a
//! network change the client restarts ICE and checks from a new address with a new username
//! fragment, while the server's own credentials stay the same. The check still proves itself
//! with the server's password, so the server can accept it at once: it needs the new fragment,
//! which is in the check's `USERNAME`, and nothing else. This module reads that message and
//! keeps track of where to send. Verifying the message integrity is left to the ICE agent: a
//! path is only adopted once the agent has answered the check with success.

const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_USERNAME: u16 = 0x0006;
const ATTR_USE_CANDIDATE: u16 = 0x0025;

/// A STUN keepalive is not possible from an ICE-lite stack without its own transaction, so a
/// quiet path is kept audibly alive with a datagram that is neither STUN, DTLS nor RTP: the
/// receiver counts it and throws it away.
pub const KEEPALIVE: [u8; 4] = [0xff; 4];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRequest<'a> {
    /// Our username fragment.
    pub local_ufrag: &'a str,
    /// The sender's.
    pub remote_ufrag: &'a str,
    /// The sender wants to use this path for media.
    pub use_candidate: bool,
}

fn header(data: &[u8]) -> Option<(u16, usize)> {
    let bytes: &[u8; 20] = data.get(..20)?.try_into().ok()?;
    if u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) != MAGIC_COOKIE {
        return None;
    }
    let kind = u16::from_be_bytes([bytes[0], bytes[1]]);
    let length = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    (kind < 0x4000).then_some((kind, (20 + length).min(data.len())))
}

pub fn parse_binding_request(data: &[u8]) -> Option<BindingRequest<'_>> {
    let (kind, end) = header(data)?;
    if kind != BINDING_REQUEST {
        return None;
    }
    let mut at = 20;
    let mut names = None;
    let mut use_candidate = false;
    while at + 4 <= end {
        let attribute = u16::from_be_bytes([data[at], data[at + 1]]);
        let length = usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
        let value = data.get(at + 4..at + 4 + length)?;
        match attribute {
            ATTR_USERNAME => names = std::str::from_utf8(value).ok()?.split_once(':'),
            ATTR_USE_CANDIDATE => use_candidate = true,
            _ => {}
        }
        at += 4 + length.next_multiple_of(4);
    }
    let (local_ufrag, remote_ufrag) = names?;
    Some(BindingRequest {
        local_ufrag,
        remote_ufrag,
        use_candidate,
    })
}

/// Whether a datagram we are about to send is a successful answer to a connectivity check.
pub fn is_binding_success(data: &[u8]) -> bool {
    header(data).is_some_and(|(kind, _)| kind == BINDING_SUCCESS)
}

/// Where to send to one peer: the path it last asked for, once that check was verified.
#[derive(Debug, Clone)]
pub struct PathTracker<A> {
    current: Option<A>,
    nominated: bool,
    restarted: bool,
}

impl<A> Default for PathTracker<A> {
    fn default() -> Self {
        PathTracker {
            current: None,
            nominated: false,
            restarted: false,
        }
    }
}

impl<A: Copy + PartialEq> PathTracker<A> {
    /// A verified check arrived over `path`. A path the peer has not chosen only counts while
    /// there is nothing better; `alive` says that the current one still carries traffic.
    pub fn verified(&mut self, path: A, use_candidate: bool, alive: bool) {
        if use_candidate || !self.nominated || (self.restarted && !alive) {
            self.current = Some(path);
            self.nominated |= use_candidate;
            self.restarted = false;
        }
    }

    /// The peer started over, so what it chose before is likely gone: take the first path that
    /// checks out instead of waiting another round trip to be told.
    pub fn restarted(&mut self) {
        self.restarted = true;
    }

    pub fn current(&self) -> Option<A> {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(username: &str, use_candidate: bool) -> Vec<u8> {
        let mut attributes = Vec::new();
        attributes.extend_from_slice(&ATTR_USERNAME.to_be_bytes());
        attributes.extend_from_slice(&(username.len() as u16).to_be_bytes());
        attributes.extend_from_slice(username.as_bytes());
        attributes.resize(attributes.len().next_multiple_of(4), 0);
        if use_candidate {
            attributes.extend_from_slice(&[0x00, 0x25, 0x00, 0x00]);
        }
        let mut message = vec![0x00, 0x01];
        message.extend_from_slice(&(attributes.len() as u16).to_be_bytes());
        message.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        message.extend_from_slice(&[7; 12]);
        message.extend(attributes);
        message
    }

    #[test]
    fn reads_both_fragments_and_the_nomination() {
        let message = request("serv:clnt2", true);
        let parsed = parse_binding_request(&message).unwrap();
        assert_eq!(
            parsed,
            BindingRequest {
                local_ufrag: "serv",
                remote_ufrag: "clnt2",
                use_candidate: true
            }
        );
        assert!(
            !parse_binding_request(&request("a:b", false))
                .unwrap()
                .use_candidate
        );
        assert!(parse_binding_request(&KEEPALIVE).is_none());
        assert!(!is_binding_success(&message));
    }

    #[test]
    fn follows_the_chosen_path_only() {
        let mut path = PathTracker::default();
        path.verified(1, false, false);
        path.verified(2, true, true);
        path.verified(1, false, false);
        assert_eq!(path.current(), Some(2));
        path.verified(3, true, true);
        assert_eq!(path.current(), Some(3));
        path.restarted();
        // Starting over by mistake does not cost a path that works.
        path.verified(9, false, true);
        assert_eq!(path.current(), Some(3));
        path.verified(4, false, false);
        path.verified(5, false, false);
        assert_eq!(path.current(), Some(4));
    }
}
