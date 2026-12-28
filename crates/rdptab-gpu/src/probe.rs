//! Per-platform native GPU backend preference and `rdptab doctor --json` probe.

use serde::{Deserialize, Serialize};

/// Returns the fastest native `wgpu` backend for the current OS.
///
/// - Windows: Direct3D 12 (`DX12`)
/// - macOS: Metal (`METAL`)
/// - Linux / BSD: Vulkan (`VULKAN`)
pub const fn preferred_backends() -> wgpu::Backends {
    #[cfg(target_os = "windows")]
    {
        wgpu::Backends::DX12
    }
    #[cfg(target_os = "macos")]
    {
        wgpu::Backends::METAL
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        wgpu::Backends::VULKAN
    }
}

/// Summary of the selected GPU adapter for `rdptab doctor --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuProbeResult {
    /// Target native backend name (`Dx12`, `Metal`, `Vulkan`, etc.).
    pub backend: String,
    /// Adapter name reported by the OS/driver.
    pub adapter_name: String,
    /// Adapter category (`DiscreteGpu`, `IntegratedGpu`, `Cpu`, etc.).
    pub device_type: String,
    /// Driver description reported by the OS.
    pub driver: String,
    /// Whether `RDPTab` landed on its preferred native backend (not fallback).
    pub preferred_backend_active: bool,
}

/// Requests the best `wgpu::Adapter` using the OS-preferred backend first,
/// falling back cleanly to any available backend or software adapter (WARP/llvmpipe).
pub fn select_best_adapter(
    compatible_surface: Option<&wgpu::Surface<'_>>,
) -> Option<(wgpu::Instance, wgpu::Adapter, bool)> {
    let preferred = preferred_backends();

    // Try the OS-preferred native backend exclusively first (e.g. DX12 on Windows,
    // avoiding noisy Vulkan ICD loader warnings when only DX12 is needed).
    if compatible_surface.is_none() {
        let native_instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: preferred,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        if let Ok(adapter) = pollster::block_on(native_instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            },
        )) {
            return Some((native_instance, adapter, true));
        }
        if let Ok(adapter) = pollster::block_on(native_instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            },
        )) {
            return Some((native_instance, adapter, true));
        }
    }

    let fallback_instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());

    if let Ok(adapter) = pollster::block_on(fallback_instance.request_adapter(
        &wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        },
    )) {
        let is_pref = preferred.contains(wgpu::Backends::from(adapter.get_info().backend));
        return Some((fallback_instance, adapter, is_pref));
    }

    if let Ok(adapter) = pollster::block_on(fallback_instance.request_adapter(
        &wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface,
            force_fallback_adapter: true,
            apply_limit_buckets: false,
        },
    )) {
        let is_pref = preferred.contains(wgpu::Backends::from(adapter.get_info().backend));
        return Some((fallback_instance, adapter, is_pref));
    }

    None
}

/// Probes GPU availability and returns structured metadata for `rdptab doctor --json`.
pub fn probe_gpu() -> Option<GpuProbeResult> {
    let (_instance, adapter, preferred_active) = select_best_adapter(None)?;
    let info = adapter.get_info();
    Some(GpuProbeResult {
        backend: format!("{:?}", info.backend),
        adapter_name: info.name,
        device_type: format!("{:?}", info.device_type),
        driver: if info.driver_info.is_empty() {
            info.driver
        } else {
            format!("{} ({})", info.driver, info.driver_info)
        },
        preferred_backend_active: preferred_active,
    })
}
