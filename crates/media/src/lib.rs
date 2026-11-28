//! TwinCursor media: screen capture, WebRTC transport via LiveKit, and latency measurement.
//!
//! All media lives here in Rust, never in the app's webview (see CLAUDE.md).

pub mod adapt;
pub mod audio;
pub mod capture;
pub mod clock;
pub mod latency;
pub mod link;
pub mod marker;
pub mod netstats;
pub mod pattern;
pub mod ping;
pub mod publish;
pub mod quality;
pub mod stats;
pub mod subscribe;
pub mod token;
pub mod viewport;
pub mod wire;
