# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in RDPTab, please report it privately via GitHub Security Advisories on `BlueBlock/rdp-tab` rather than opening a public issue. Please include reproduction steps, affected versions, and redacted diagnostic output (never include real credentials, private keys, certificates, or internal hostnames/IPs).

For vulnerabilities in the underlying RDP protocol stack itself, see [Devolutions/IronRDP's security policy](https://github.com/Devolutions/IronRDP/security).

## Security Design Invariants

- **Zero plaintext password storage & no custom vault:** RDPTab never stores passwords in config files or custom encrypted databases. Authentication relies on native OS SSO (Windows SSPI Kerberos/NTLM/CredSSP), native OS credential stores (Windows Credential Manager, macOS Keychain, Linux Secret Service), or ephemeral in-memory prompts zeroized after use.
- **Strict TLS verification by default:** Server TLS certificates are validated against OS trust roots, with explicit interactive TOFU fingerprint pinning (`known_certs.toml`) for self-signed or homelab hosts—never silent certificate bypass by default.
- **Explicit resource redirection:** Local drive/folder redirection (`rdpdr`), clipboard sharing, and audio are opt-in and scoped per tab/host; RDPTab never redirects all local drives (`*`) by default.
- **Zero telemetry / zero third-party CDNs / zero cloud AI:** RDPTab makes zero background phone-home requests, collects zero analytics or crash reports, bundles all UI assets locally, and embeds zero cloud AI SDKs.

## Ownership & Supply-Chain Stewardship

- **Not for sale / no silent handoffs:** I will never quietly sell, monetize, or transfer ownership of this repository, its release pipelines, or any downstream package manifests.
- **Public advance notice:** I will announce publicly in a pinned GitHub issue and release notes *before* adding another maintainer with commit/release access or transferring ownership.
- **Archive cleanly over unvetted handover:** If I ever step away without a vetted, publicly announced successor, I will archive this repository cleanly so users can inspect and fork it openly rather than handing control to an unknown third party.
- **Verifiable releases & signed provenance:** Official release artifacts are built exclusively in CI with SHA-256 checksums and build provenance attestations (never uploaded manually), and new commits and release tags are cryptographically SSH-signed (`Verified` on GitHub).
