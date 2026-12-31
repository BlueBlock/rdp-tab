# RDPTab

**Fast, native, cross-platform tabbed RDP client** — written in Rust and powered by [IronRDP](https://github.com/Devolutions/IronRDP).

[![CI](https://github.com/BlueBlock/rdp-tab/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/BlueBlock/rdp-tab/actions/workflows/ci.yml)
[![CodeQL](https://github.com/BlueBlock/rdp-tab/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/BlueBlock/rdp-tab/actions/workflows/codeql.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

> **Status:** V1 Release Candidate (`v0.1.0-rc.4`) — Slices 1–5 complete (native DX12/Metal/Vulkan GPU dirty-rect rendering, live multi-tab IronRDP sessions, Obsidian Dark UI, compact collapsible `hosts.toml` tree & reusable OS credentials, read-only `.rdp` watcher, `Ctrl+K` Quick Switcher, aspect-ratio-preserving live GPU Tab Wall, borderless fullscreen mini-bar, Windows `WH_KEYBOARD_LL` keyboard grab, single-instance Named Pipe IPC, categorized Settings with startup session restore, active-tab audio/volume & clipboard arbitration, dynamic opt-in `rdpdr` folder sharing, native Windows Hyper-V WMI discovery & `vmconnect`, two-stage SHA-256 verified updates, and cross-platform CI/release packaging). See [docs/v1-spec.md](docs/v1-spec.md) for the full design.

## Highlights

- **Fastest native path on each OS:** Direct3D 12 + Windows Media Foundation H.264/AVC444 + Windows SSPI/Credential Manager + Hyper-V VMConnect on Windows; Metal + Keychain on macOS; Vulkan + Secret Service on Linux.
- **Zero-conversion dirty-rect GPU rendering:** Uploads IronRDP dirty rectangles directly into per-tab `wgpu` `Bgra8Unorm` textures—smooth compositing plus virtually free live **Tab Wall** thumbnails.
- **Built for many Windows machines:** Tab strip, collapsible `hosts.toml` folder tree, read-only `.rdp` folder watch (works seamlessly alongside [RdpCraft](https://github.com/BlueBlock/rdp-craft)), Quick Connect, `Ctrl+K` switcher, dynamic resize, smart keyboard grab, active-tab clipboard/audio arbitration, explicit/hot-plug `rdpdr` folder sharing, and Windows Hyper-V WMI VM discovery.
- **Privacy & security:** Zero plaintext passwords on disk, zero background telemetry or automatic update checks (explicit on-demand `rdptab update` / **Updates** button only, with strict `SHA256SUMS` verification before launching Windows Installer), zero third-party CDNs, zero cloud AI SDKs. See [SECURITY.md — Ownership & Supply-Chain Stewardship](SECURITY.md#ownership--supply-chain-stewardship).

## Install & Update

Official release artifacts are built exclusively in GitHub Actions with `SHA256SUMS` and SLSA build provenance attestations:

- **Windows (`x86_64`):** Install `rdptab-v<ver>-windows-x86_64.msi` (per-machine WiX MSI with Start Menu & Desktop shortcuts, custom icon, `rdptab.com` console shim, and `PATH`; upgrades in place cleanly) or extract `rdptab-v<ver>-windows-x86_64.zip` (portable).
- **macOS (`arm64`):** Open `rdptab-v<ver>-macos-arm64.dmg` (or extract `.tar.gz`) and drag `RDPTab.app` to Applications.
- **Linux (`x86_64` & `arm64`):** Extract `rdptab-v<ver>-linux-<arch>.tar.gz` (includes `bin/rdptab`, `.desktop`, and AppStream metainfo).

Check for updates or run an opt-in SHA-256 verified Windows MSI upgrade on demand:

```powershell
rdptab update                  # Check GitHub Releases (never runs automatically)
rdptab update --install        # Download, SHA-256 verify against SHA256SUMS, and launch msiexec (Windows)
rdptab doctor --json           # Probe GPU backend, H.264 decoder, SSPI, and OS credential store
rdptab hyperv --json           # Discover local Windows Hyper-V VMs via native WMI
```

## Contributing Upstream to IronRDP

RDPTab pins `Devolutions/IronRDP` to a known commit in `Cargo.toml`. To iterate on upstream fixes live against a sibling `../IronRDP` checkout, copy `.cargo/config.toml.example` to `.cargo/config.toml` (gitignored) and uncomment the `[patch."https://github.com/Devolutions/IronRDP"]` entries.

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.
