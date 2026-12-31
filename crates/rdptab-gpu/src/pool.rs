//! Per-tab `Bgra8Unorm` GPU texture pool with zero-swizzle dirty-rect uploads
//! and an `egui_wgpu::CallbackTrait` blit pipeline shared by the active viewport
//! and live Tab Wall thumbnails.

use std::collections::HashMap;

use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use wgpu::util::DeviceExt as _;

/// Diagnostic metrics for a single tab's GPU desktop texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopTextureStats {
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// Cumulative count of dirty-rect GPU uploads.
    pub dirty_uploads: u64,
}

#[derive(Debug)]
struct TabGpuTexture {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    uv_buffer: wgpu::Buffer,
    uv_rect: [f32; 4],
    bind_group_linear: wgpu::BindGroup,
    bind_group_nearest: wgpu::BindGroup,
    dirty_uploads: u64,
}

/// Shared GPU pipeline and per-tab `Bgra8Unorm` texture pool stored inside
/// `egui_wgpu::Renderer::callback_resources`.
#[derive(Debug)]
pub struct DesktopGpuResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
    nearest_sampler: wgpu::Sampler,
    textures: HashMap<u64, TabGpuTexture>,
}

impl DesktopGpuResources {
    /// Compiles the opaque-alpha WGSL blit pipeline for `target_format`.
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rdptab_desktop_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rdptab_desktop_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(16),
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rdptab_desktop_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rdptab_desktop_blit_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("rdptab_desktop_sampler_linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let nearest_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("rdptab_desktop_sampler_nearest"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        Self {
            pipeline,
            bind_group_layout,
            linear_sampler,
            nearest_sampler,
            textures: HashMap::new(),
        }
    }

    /// Uploads a dirty rectangle of packed `0x00RRGGBB` pixels directly to the
    /// tab's `Bgra8Unorm` GPU texture without CPU swizzling.
    ///
    /// Reallocates the GPU texture only when `(full_width, full_height)` changes.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_dirty_rect(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tab_id: u64,
        full_width: u32,
        full_height: u32,
        left: u32,
        top: u32,
        rect_width: u32,
        rect_height: u32,
        pixels_0x00rrggbb: &[u32],
    ) -> bool {
        if !validate_dirty_upload(
            full_width,
            full_height,
            left,
            top,
            rect_width,
            rect_height,
            pixels_0x00rrggbb.len(),
        ) {
            return false;
        }

        let needs_alloc = self
            .textures
            .get(&tab_id)
            .is_none_or(|t| t.width != full_width || t.height != full_height);

        if needs_alloc {
            let entry = self.allocate_tab_texture(device, queue, full_width, full_height);
            self.textures.insert(tab_id, entry);
        }

        let Some(entry) = self.textures.get_mut(&tab_id) else {
            return false;
        };

        // Direct zero-swizzle byte slice of little-endian `0x00RRGGBB` (`[B, G, R, 0x00]`).
        let bytes: &[u8] = bytemuck::cast_slice(pixels_0x00rrggbb);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &entry.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: left,
                    y: top,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(rect_width * 4),
                rows_per_image: Some(rect_height),
            },
            wgpu::Extent3d {
                width: rect_width,
                height: rect_height,
                depth_or_array_layers: 1,
            },
        );
        entry.dirty_uploads += 1;
        true
    }

    fn allocate_tab_texture(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        full_width: u32,
        full_height: u32,
    ) -> TabGpuTexture {
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("rdptab_desktop_bgra8"),
                size: wgpu::Extent3d {
                    width: full_width,
                    height: full_height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &vec![0u8; (full_width as usize) * (full_height as usize) * 4],
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let default_uv: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        let uv_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rdptab_desktop_uv_uniform"),
            contents: bytemuck::cast_slice(&default_uv),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind_group_linear = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rdptab_desktop_bg_linear"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uv_buffer.as_entire_binding(),
                },
            ],
        });
        let bind_group_nearest = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rdptab_desktop_bg_nearest"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.nearest_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uv_buffer.as_entire_binding(),
                },
            ],
        });
        TabGpuTexture {
            width: full_width,
            height: full_height,
            texture,
            uv_buffer,
            uv_rect: default_uv,
            bind_group_linear,
            bind_group_nearest,
            dirty_uploads: 0,
        }
    }

    /// Releases the GPU texture owned by a closed tab.
    pub fn remove_tab(&mut self, tab_id: u64) {
        self.textures.remove(&tab_id);
    }

    /// Returns texture dimensions and upload count for a tab, if allocated.
    pub fn stats(&self, tab_id: u64) -> Option<DesktopTextureStats> {
        self.textures.get(&tab_id).map(|t| DesktopTextureStats {
            width: t.width,
            height: t.height,
            dirty_uploads: t.dirty_uploads,
        })
    }
}

/// Validates dimensions and pixel slice length before issuing a GPU dirty-rect upload.
pub fn validate_dirty_upload(
    full_width: u32,
    full_height: u32,
    left: u32,
    top: u32,
    rect_width: u32,
    rect_height: u32,
    pixel_len: usize,
) -> bool {
    if full_width == 0 || full_height == 0 || rect_width == 0 || rect_height == 0 {
        return false;
    }
    let Some(right_excl) = left.checked_add(rect_width) else {
        return false;
    };
    let Some(bottom_excl) = top.checked_add(rect_height) else {
        return false;
    };
    if right_excl > full_width || bottom_excl > full_height {
        return false;
    }
    let Some(expected) = (rect_width as usize).checked_mul(rect_height as usize) else {
        return false;
    };
    pixel_len == expected
}

/// `egui_wgpu` paint callback that blits a tab's `Bgra8Unorm` GPU texture directly
/// into any `egui` rect (used for both the main viewport and Tab Wall thumbnails).
#[derive(Debug, Clone, Copy)]
pub struct DesktopBlitCallback {
    /// Tab whose GPU texture should be sampled.
    pub tab_id: u64,
    /// UV sub-rect `[u_min, v_min, u_max, v_max]` sampled inside the callback rect.
    pub uv_rect: [f32; 4],
    /// Use crisp `FilterMode::Nearest` when 1:1 physical pixel aligned; `Linear` otherwise.
    pub nearest: bool,
}

impl DesktopBlitCallback {
    /// Creates a full-frame (`[0, 0, 1, 1]`) blit callback.
    #[must_use]
    pub const fn full(tab_id: u64, nearest: bool) -> Self {
        Self {
            tab_id,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            nearest,
        }
    }
}

impl CallbackTrait for DesktopBlitCallback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(res) = callback_resources.get_mut::<DesktopGpuResources>()
            && let Some(tex) = res.textures.get_mut(&self.tab_id)
            && tex.uv_rect.map(f32::to_bits) != self.uv_rect.map(f32::to_bits)
        {
            tex.uv_rect = self.uv_rect;
            queue.write_buffer(&tex.uv_buffer, 0, bytemuck::cast_slice(&self.uv_rect));
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<DesktopGpuResources>() else {
            return;
        };
        let Some(tex) = res.textures.get(&self.tab_id) else {
            return;
        };
        render_pass.set_pipeline(&res.pipeline);
        let bg = if self.nearest {
            &tex.bind_group_nearest
        } else {
            &tex.bind_group_linear
        };
        render_pass.set_bind_group(0, bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_upload_validation_checks_bounds_and_len() {
        assert!(validate_dirty_upload(1920, 1080, 100, 200, 64, 32, 64 * 32));
        assert!(!validate_dirty_upload(1920, 1080, 1900, 0, 64, 32, 64 * 32));
        assert!(!validate_dirty_upload(1920, 1080, 0, 0, 64, 32, 10));
        assert!(!validate_dirty_upload(0, 1080, 0, 0, 1, 1, 1));
    }

    #[test]
    fn little_endian_0x00rrggbb_matches_bgra8_byte_order() {
        let pixel: u32 = 0x0012_3456; // R=0x12, G=0x34, B=0x56, A=0x00
        let bytes: &[u8] = bytemuck::bytes_of(&pixel);
        assert_eq!(bytes, &[0x56, 0x34, 0x12, 0x00]);
    }
}
