//! Native text, bitmap and on-demand file synchronization for desktop clients.
//!
//! Controllers use [`opt_in()`] for an exclusive, window-owned lease. The
//! host uses [`clipboard::ClipSync`] directly for its authorized sessions.

pub mod clipboard;
pub mod clipfiles;
mod opt_in;

pub use opt_in::{ClipboardControl, opt_in};
