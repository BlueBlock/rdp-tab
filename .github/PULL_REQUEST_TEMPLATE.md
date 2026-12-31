## Summary

<!-- Briefly describe what changed and why. Link related issues (e.g. `Fixes #123`). -->

## Safety & Invariants Checklist

- [ ] Zero plaintext passwords on disk, zero telemetry, zero third-party CDNs, and zero cloud AI SDKs.
- [ ] Strict TLS verification remains enabled by default (no silent certificate bypass).
- [ ] Clipboard/audio arbitration keeps a single active owner unless explicitly opted in.
- [ ] `.rdp` file import remains read-only (no mutation of imported `.rdp` files).
- [ ] New behavior is covered by unit or integration tests.

## Verification

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings`
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`
- [ ] `cargo test --workspace --locked`
- [ ] `cargo deny check advisories bans licenses sources` (if dependencies changed)
- [ ] `README.md` / `AGENTS.md` / `docs/v1-spec.md` updated (if CLI flags, config format, or architecture changed)
