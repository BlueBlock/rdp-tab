//! `wgpu` DX12 / Metal / Vulkan renderer and per-tab dirty-rect texture pool.
//!
//! Selects the fastest native GPU API on each OS (`DX12` on Windows, `Metal` on
//! macOS, `Vulkan` on Linux) with automatic fallback to software adapters on
//! GPU-less VMs, and uploads `IronRDP`'s packed `0x00RRGGBB` dirty rectangles
//! straight into `Bgra8Unorm` GPU textures with zero CPU pixel conversion.

pub mod pool;
pub mod probe;

pub use pool::{DesktopBlitCallback, DesktopGpuResources, DesktopTextureStats};
pub use probe::{GpuProbeResult, preferred_backends, probe_gpu};
