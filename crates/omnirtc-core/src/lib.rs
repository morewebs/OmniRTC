//! What to send, when, at which quality and over which path. No sockets, clocks or threads:
//! callers pass in packets and the current time.
//!
//! - [`bwe`]: how much one receiver's downlink carries, telling radio loss from a full link.
//! - [`allocator`]: which video layers fit that budget.
//! - [`pacer`]: releasing video at a steady rate.
//! - [`numbering`]: outgoing sequence numbers across loss, late packets and layer changes.
//! - [`video`]: keyframes and temporal layers in VP8 and H.264 payloads.
//! - [`red`]: redundant audio (RFC 2198) and how much of it a listener needs.
//! - [`ration`] and [`opus`]: fitting several voices into a narrow link.
//! - [`path`]: following a peer to a new network without signalling.

pub mod allocator;
pub mod bwe;
pub mod numbering;
pub mod opus;
pub mod pacer;
pub mod path;
pub mod ration;
pub mod red;
pub mod video;
