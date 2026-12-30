# RDPTab

**Fast, native, cross-platform tabbed RDP client** — written in Rust and powered by [IronRDP](https://github.com/Devolutions/IronRDP).

> **Status:** Active development — Slice 1 (GPU/platform POC), Slice 2 (live multi-tab IronRDP sessions), Slice 3 (Host Sidebar, read-only `.rdp` watcher, `Ctrl+K` Quick Switcher, polished live Tab Wall, and borderless fullscreen mini-bar), and Slice 4 (multi-tab audio & clipboard arbitration, explicit/hot-plug `rdpdr` folder sharing, native Windows Hyper-V WMI discovery & `vmconnect`, RD Gateway badges, and auto-reconnect countdown UX) complete. See [docs/v1-spec.md](docs/v1-spec.md) for the full design and implementation slices.

## Highlights (Planned V1)

- **Fastest native path on each OS:** Direct3D 12 + Windows Media Foundation H.264/AVC444 + Windows SSPI/Credential Manager + Hyper-V VMConnect on Windows; Metal + Keychain on macOS; Vulkan + Secret Service on Linux.
- **Zero-conversion dirty-rect GPU rendering:** Uploads IronRDP dirty rectangles directly into per-tab `wgpu` `Bgra8Unorm` textures—smooth compositing plus virtually free live **Tab Wall** thumbnails.
- **Built for many Windows machines:** Tab strip, collapsible `hosts.toml` folder tree, read-only `.rdp` folder watch (works seamlessly alongside [RdpCraft](https://github.com/BlueBlock/rdp-craft)), Quick Connect, `Ctrl+K` switcher, dynamic resize, smart keyboard grab, and active-tab clipboard/audio arbitration.
- **Privacy & security:** Zero plaintext passwords on disk, zero telemetry, zero third-party CDNs, zero cloud AI SDKs. See [SECURITY.md — Ownership & Supply-Chain Stewardship](SECURITY.md#ownership--supply-chain-stewardship).

## Contributing Upstream to IronRDP

RDPTab pins `Devolutions/IronRDP` to a known commit in `Cargo.toml`. To iterate on upstream fixes live against a sibling `../IronRDP` checkout, copy `.cargo/config.toml.example` to `.cargo/config.toml` (gitignored) and uncomment the `[patch."https://github.com/Devolutions/IronRDP"]` entries.

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.
