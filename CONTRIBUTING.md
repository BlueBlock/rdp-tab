# Contributing to RDPTab

Thank you for considering contributing to **RDPTab**!

## Development Setup

Requirements:
- Rust `1.95+` (`rustup` with `rustfmt` and `clippy`)
- On Linux, native build headers for audio, Vulkan, and Wayland/X11:
  `build-essential clang cmake libasound2-dev libvulkan-dev libwayland-dev libx11-dev libxcb1-dev libxcursor-dev libxi-dev libxkbcommon-dev libxrandr-dev nasm pkg-config`

```bash
# Run formatting, lints, rustdoc, and all workspace tests
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked
```

If you have `cargo-deny` installed, also verify supply-chain, advisory, and license checks:

```bash
cargo deny check advisories bans licenses sources
```

## Iterating Against a Local IronRDP Checkout

RDPTab pins `Devolutions/IronRDP` to a specific commit revision in `Cargo.toml` (enforced by `deny.toml`). To test upstream protocol fixes locally against a sibling `../IronRDP` checkout, copy `.cargo/config.toml.example` to `.cargo/config.toml` (gitignored) and uncomment the `[patch."https://github.com/Devolutions/IronRDP"]` entries.

## Core Engineering Invariants

Please preserve these invariants in all contributions:

1. **Zero Plaintext Passwords & Zero Telemetry:** Never persist plaintext passwords, embed custom password vaults, add telemetry/analytics/crash reporting, load third-party CDNs, or embed cloud AI SDKs.
2. **Strict TLS Verification by Default:** Validate certificates against OS trust roots with explicit interactive TOFU pinning (`known_certs.toml`) for self-signed hosts — never silently skip TLS validation by default.
3. **Zero-Swizzle Dirty-Rect GPU Path:** Keep IronRDP `DesktopUpdate` uploads flowing directly into per-tab `wgpu` `Bgra8Unorm` textures over dirty rectangles without unnecessary CPU pixel conversions or full-frame copies.
4. **Single Active Clipboard/Audio Owner:** Background tabs must not contend for the local clipboard or mix audio unless explicitly opted in by the user.
5. **Read-Only `.rdp` Import:** RDPTab imports `.rdp` files read-only; `.rdp` authoring and signing belong in [RdpCraft](https://github.com/BlueBlock/rdp-craft).
6. **Lean, Audited Dependencies:** Keep the dependency tree compatible with `deny.toml` (`cargo deny check advisories bans licenses sources`).

## Pull Request Process

1. Fork the repository and create a focused branch off `main`.
2. Add or update tests covering your change.
3. Run the verification commands above before opening a PR.
4. Fill out the pull request checklist clearly describing what changed and why.

## Reporting Security Issues

Please see [SECURITY.md](SECURITY.md) — never open public issues for security vulnerabilities.
