# RDPTab — Architecture & Developer Map

## Overview

`RDPTab` is a fast, native, cross-platform tabbed RDP client written in Rust and powered by [IronRDP](https://github.com/Devolutions/IronRDP) (`MIT OR Apache-2.0`). It uses the fastest native GPU and OS stack on each platform: Direct3D 12 + Media Foundation H.264/AVC444 + Windows SSPI/Credential Manager + Hyper-V VMConnect on Windows, Metal + Keychain on macOS, and Vulkan + Secret Service on Linux.

## Planned Workspace Layout

| Path | Role | Platform |
|---|---|---|
| `crates/rdptab-core` | Pure-Rust host library (`hosts.toml`), read-only `.rdp` file importer, tab & focus state machine, keyboard grab/chord rules, TLS TOFU certificate pin store (`known_certs.toml`), diagnostic redactor | Platform-independent (100% unit-testable) |
| `crates/rdptab-platform` | Native OS adapters behind traits: Windows Credential Manager / macOS Keychain / Linux Secret Service, native Dark/Light titlebar & Mica, local folder/drive enumeration, Windows Hyper-V VM discovery | Windows / macOS / Linux |
| `crates/rdptab-engine` | Async multi-session Tokio manager wrapping `ironrdp-client`: per-tab session supervision, dirty-rect `DesktopUpdate` delivery, active-tab clipboard & audio arbiter, debounced dynamic resize (`DisplayControl`), auto-reconnect, hot-plug `rdpdr` drives, Windows `vmconnect` | Cross-platform |
| `crates/rdptab-gpu` | `wgpu` renderer (DX12 on Windows, Metal on macOS, Vulkan on Linux, automatic software fallback): per-tab `Bgra8Unorm` texture pool with zero-swizzle dirty-rect `queue.write_texture`, opaque-alpha WGSL blit shader, and zero-copy live Tab Wall thumbnail sampling | Cross-platform |
| `crates/rdptab` | Main `rdptab` binary: `clap` CLI (`connect`, `open`, `hosts`, `doctor --json`) + `winit`/`egui-wgpu` tabbed UI (tab bar, collapsible sidebar, quick-connect, live Tab Wall, TLS trust dialog, per-tab controls) | Cross-platform |

## Key Invariants

- **Zero plaintext passwords, zero telemetry, zero third-party CDNs, zero cloud AI SDKs.**
- **Zero-swizzle dirty-rect GPU path:** `ironrdp-client`'s `DesktopUpdate` (`0x00RRGGBB` `Vec<u32>`) uploads directly into `wgpu::TextureFormat::Bgra8Unorm` over the dirty `InclusiveRectangle` without CPU pixel conversion or full-frame copies.
- **Single active clipboard/audio owner:** Background tabs never fight over the local host clipboard or mix unwanted audio without explicit user opt-in.
- **Clean separation from `RdpCraft`:** RDPTab imports existing `.rdp` files read-only; `.rdp` editing, `rdpsign.exe`, and GPO tooling remain in `RdpCraft`.
- **Upstream IronRDP workflow:** Pin `Devolutions/IronRDP` to a specific commit in `Cargo.toml`; copy `.cargo/config.toml.example` to gitignored `.cargo/config.toml` to test fixes live against a sibling `../IronRDP` fork checkout.
- **Spec:** See [docs/v1-spec.md](docs/v1-spec.md) for full architecture, platform matrix, v1 slices, and deferred decisions.
