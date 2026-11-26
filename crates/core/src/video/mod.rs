//! Pure, GStreamer-free video rules used by the video engine.

pub mod backoff;
pub mod display;
pub mod layout;
pub mod limits;
pub mod watchdog;

pub use backoff::Backoff;
pub use display::{detect_display, parse_mode};
pub use layout::{full, grid_tile, Rect};
pub use limits::main_stream_supported;
