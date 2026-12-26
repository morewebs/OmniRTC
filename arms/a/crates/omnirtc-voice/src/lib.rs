//! Voice packets that survive loss. No sockets, clocks or threads: packets and "now" come in
//! as arguments.
//!
//! [`packet`] reads the wire format a sender produces, [`relay`] decides who gets a packet that
//! travels outside the media path, and [`Limiter`] bounds what one sender may push.

mod limiter;
pub mod packet;
pub mod relay;

pub use limiter::Limiter;
