//! Async multi-session RDP supervisor and dirty-rect frame contract for `RDPTab`.
//!
//! `DesktopFrameUpdate` intentionally matches `IronRDP`'s `ironrdp_client::rdp::DesktopUpdate`
//! pixel layout (`0x00RRGGBB` `Vec<u32>` + inclusive dirty rectangle) so Slice 2
//! wires live `ironrdp-client` sessions directly into `rdptab-gpu` with zero pixel conversion.

pub mod demo;
pub mod frame;

pub use demo::spawn_demo_session;
pub use frame::{DesktopFrameUpdate, DirtyRect, SessionCommand, SessionEvent};
