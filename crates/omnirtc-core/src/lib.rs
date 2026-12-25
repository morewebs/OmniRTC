//! What to send, when, at which quality and over which path. No sockets, clocks or threads:
//! callers pass in packets and the current time.
//!
//! - [`bwe`]: how much one receiver's downlink carries, telling radio loss from a full link.
//! - [`allocator`]: which video layers fit that budget.
//! - [`pacer`]: releasing video at a steady rate.
//! - [`numbering`]: outgoing sequence numbers across loss, late packets and layer changes.
//! - [`video`]: keyframes and temporal layers in VP8, VP9 and H.264 payloads.
//! - [`red`]: redundant audio (RFC 2198) and how much of it a listener needs.
//! - [`repair`]: how much may be spent on making loss not matter, and on what.
//! - [`fec`]: parity for video, so that a lost packet need not be asked for.
//! - [`ration`] and [`opus`]: fitting several voices into a narrow link.
//! - [`path`]: following a peer to a new network without signalling.

pub mod allocator;
pub mod bwe;
pub mod fec;
pub mod numbering;
pub mod opus;
pub mod pacer;
pub mod path;
pub mod ration;
pub mod red;
pub mod repair;
pub mod request;
pub mod video;
