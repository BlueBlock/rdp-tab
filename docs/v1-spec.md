# RDPTab — V1 Specification

> **Status:** Draft — Ready for review before Slice 1 implementation
> **Repository:** `C:\source\rdp-tab` (`BlueBlock/rdp-tab`)
> **License:** Dual `MIT OR Apache-2.0` (`LICENSE-MIT` + `LICENSE-APACHE`)
> **Protocol Engine:** [Devolutions/IronRDP](https://github.com/Devolutions/IronRDP) (pinned commit `a0d1161d035d53c4cd5a54f8b87569394e86f5c0`, with local sibling `../IronRDP` patch workflow for upstream PRs)

---

## 1. Goals & Non-Goals

### Goals
- **Fastest native rendering & platform integration on every OS:** Direct3D 12 + Windows Media Foundation H.264/AVC444 + Windows SSPI/CredMan on Windows; Metal + Keychain on macOS; Vulkan + Secret Service on Linux.
- **Semi-simple, rock-solid tabbed RDP client:** Open 10+ concurrent Windows RDP sessions in one lightweight native window without ActiveX (`mstscax.dll`) COM/HWND airspace glitches or Electron bloat.
- **Zero-conversion dirty-rect GPU pipeline:** Upload IronRDP's `DesktopUpdate` (`0x00RRGGBB` `Vec<u32>`) straight into per-tab `wgpu` `Bgra8Unorm` textures over only the dirty rectangle, with a 1-line opaque-alpha WGSL shader—giving ~60 FPS compositing and virtually free live thumbnails.
- **First-class Windows fleet workflows:** Organized host folders (`hosts.toml`), read-only `.rdp` folder import/watch (works seamlessly alongside `RdpCraft`), Quick Connect bar, live **Tab Wall** thumbnail overview, and **Hyper-V Enhanced Session (`vmconnect`)** tabs on Windows.
- **Sensible multi-tab ergonomics:** Active-tab clipboard & audio arbitration (background tabs never fight over your clipboard or blast audio), debounced dynamic resize (`ironrdp-displaycontrol`), reliable keyboard grab/ungrab chords, and explicit TLS certificate verification with TOFU pinning.
- **Security & stewardship hygiene:** Zero plaintext passwords on disk, zero custom password vault, zero telemetry, zero third-party CDNs, zero cloud AI SDKs, dual `MIT OR Apache-2.0`.

### Non-Goals (V1)
- Replacing `.rdp` file authoring, `rdpsign.exe` signing, Win11 Explorer context menus, or Enterprise GPO ADMX (already handled by companion tool `RdpCraft`).
- Building a custom encrypted password manager / cloud-synced credential vault.
- Multi-protocol kitchen sink (SSH, VNC, Telnet, SFTP).
- Multi-monitor spanning across arbitrary physical monitor subsets (deferred to v2).

---

## 2. Per-Platform "Best Native Backend" Matrix

| Subsystem | Windows (Primary) | macOS | Linux |
|---|---|---|---|
| **GPU Backend (`wgpu`)** | **Direct3D 12** (`DX12`, WARP fallback for GPU-less VMs) | **Metal** | **Vulkan** (GL/llvmpipe fallback) |
| **H.264 / AVC444 EGFX Decode** | **Windows Media Foundation** (`ironrdp-egfx-native`, `CLSID_MSH264DecoderMFT`, zero bundled codec) | Bundled OpenH264 (`openh264` feature; VideoToolbox tracked for upstream IronRDP PR) | Bundled OpenH264 (`openh264` feature; VAAPI tracked for upstream IronRDP PR) |
| **RemoteFX Progressive** | `parallel-graphics` shared multi-session worker pool | `parallel-graphics` shared pool | `parallel-graphics` shared pool |
| **Authentication / SSO** | **Windows Native SSPI** (`native-sspi`: Kerberos, NTLM, CredSSP, RD Gateway, current-user SSO) | Pure-Rust SSPI (NTLM/Kerberos) + RD Gateway | Pure-Rust SSPI (NTLM/Kerberos) + RD Gateway |
| **Credential Storage** | **Windows Credential Manager** (`CredReadW` / `CredWriteW`) | **macOS Keychain** | **Secret Service / KWallet** |
| **Window Chrome & DPI** | Win11 Dark/Light titlebar sync + Mica (`DwmSetWindowAttribute`), per-monitor DPI | Native macOS titlebar + Retina HiDPI + optional Cmd↔Ctrl remap | Native Wayland/X11 HiDPI |
| **Clipboard / Audio / Drives** | Native Win32 clipboard, WASAPI audio, drive/folder `rdpdr` | Native macOS clipboard, CoreAudio, folder `rdpdr` | Native clipboard, PipeWire/ALSA, folder `rdpdr` |
| **Hyper-V Console** | **Native `ironrdp-vmconnect`** (Enhanced Session + SSPI current-user host auth) | N/A | N/A |

---

## 3. Architecture & Crate Layout

```mermaid
flowchart LR
    UI["rdptab (winit + egui-wgpu)<br/>Tabs · Sidebar · Quick Connect · Tab Wall"] --> GPU["rdptab-gpu (wgpu)<br/>DX12 / Metal / Vulkan<br/>Per-tab Bgra8Unorm dirty-rect textures"]
    UI --> CORE["rdptab-core (pure Rust)<br/>hosts.toml · .rdp reader · tab FSM<br/>keyboard chords · TOFU cert pins"]
    UI --> PLAT["rdptab-platform<br/>CredMan / Keychain / Secret Service<br/>Native theme · Hyper-V VM list"]
    UI --> ENG["rdptab-engine (Tokio)<br/>Per-tab RdpClient tasks<br/>Clipboard/Audio arbiter · Resize debounce"]
    ENG --> IRON["Devolutions/IronRDP<br/>ironrdp-client · egfx-native<br/>sspi-native · vmconnect · rdpdr"]
    ENG -- "DesktopUpdate (0x00RRGGBB + dirty RECT)" --> GPU
```

| Crate | Type | Responsibility |
|---|---|---|
| `rdptab-core` | Pure Rust `lib` | Host/folder schema (`hosts.toml`), read-only `.rdp` importer (UTF-16 LE BOM & UTF-8), tab lifecycle & reconnect FSM, keyboard grab/chord resolver, TLS SHA-256 TOFU pin store (`known_certs.toml`), diagnostic scrubber. Zero GUI/network dependencies; 100% unit-testable. |
| `rdptab-platform` | Cross-platform `lib` | Thin OS traits for credential lookup/save/delete, OS Dark/Light theme & Windows Mica titlebar, safe local folder/drive picker, and Windows Hyper-V VM enumeration (`vmconnect`). |
| `rdptab-engine` | Async Rust `lib` | Multi-session supervisor over `ironrdp-client`. Spawns one Tokio task per tab, translates `RdpOutputEvent` (`DesktopUpdate`, `PointerBitmap`, `AutoReconnecting`, `NetworkCharacteristics`, `Authentication`, `Terminated`) into UI/GPU messages, enforces single-active-tab clipboard & audio ownership, debounces `RdpInputEvent::Resize`, and handles hot-plug `AddRdpdrDrive`/`RemoveRdpdrDrive`. |
| `rdptab-gpu` | GPU Rust `lib` | `wgpu` device/surface manager + per-tab `Bgra8Unorm` texture atlas/pool. Uploads dirty rectangles directly via `queue.write_texture` (`bytemuck::cast_slice`), renders via an opaque-alpha WGSL shader (`vec4(tex.rgb, 1.0)`), handles crisp bilinear/nearest scaling, and exposes live texture handles to `egui` for both the active viewport and Tab Wall thumbnails. |
| `rdptab` | Native GUI + CLI bin | `clap` CLI (`connect`, `open <file.rdp>`, `hosts list --json`, `doctor --json`) + `winit`/`egui-wgpu` desktop window. |

---

## 4. V1 Feature Set (Common Workflows)

### Tabs & Multi-Session Management
- **Tabbed workspace:** Unlimited concurrent sessions in one window with live status dot (connecting, live, reconnecting, disconnected), latency/gateway badge, drag-reorder, duplicate, reconnect, and close.
- **Fast navigation:** `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+Alt+1..9` / `Ctrl+Alt+←/→`, and `Ctrl+K` fuzzy quick-switcher across open tabs, saved hosts, and imported `.rdp` files.
- **Live Tab Wall (Overview Grid):** Single toggle (`Ctrl+Alt+G` or toolbar button) shows a responsive live grid of all active tabs using their existing GPU textures—click any tile to focus.

### Host Library & `.rdp` Integration
- **Local `hosts.toml` library:** Collapsible sidebar with nested folders/groups, tags, search, and per-host overrides (resolution mode, gateway, folder shares, audio/clipboard policy, username, Windows SSPI SSO vs. CredMan target).
- **Read-only `.rdp` folder watch:** Point RDPTab at one or more folders containing `.rdp` files (including folders managed by `RdpCraft`) and launch them straight into tabs without mutating the files.
- **Quick Connect bar:** Type `host[:port]` (or `user@host`), press Enter, and open a new tab immediately.

### Display, Input & Per-Tab Ergonomics
- **Dynamic resize (`ironrdp-displaycontrol`):** Debounced (~250 ms) automatic remote desktop resize when resizing the window or toggling the sidebar, plus manual modes (**Fit & Resize**, **Smart Scale**, **1:1 Scroll**).
- **Per-tab Fullscreen (`F11` / `Ctrl+Alt+Enter`):** Borderless fullscreen for the active tab with a minimal auto-hiding top edge bar (switch tabs, send `Ctrl+Alt+Del`, ungrab, exit fullscreen).
- **Smart Keyboard Grab:** When focused and grabbed, forwards `Alt+Tab`, `Win`, `PrintScreen`, and function keys to the remote Windows host; reserves a configurable ungrab/local-command chord (default `Ctrl+Alt+Home` to ungrab, `Ctrl+Alt+←/→` to switch tabs) plus a 1-click **Send Ctrl+Alt+Del** action.
- **Custom remote cursors:** Renders server `PointerBitmap` updates cleanly.

### Channels, Auth & Security
- **Active-tab clipboard & audio arbiter:** Only the focused tab syncs the local clipboard by default (with a per-tab lock/disable toggle), and audio defaults to **Active Tab Only** (with per-tab mute/keep-playing overrides).
- **Safe folder/drive redirection (`rdpdr`):** Explicit per-host or live per-tab folder shares via `AddRdpdrDrive` / `RemoveRdpdrDrive` (never redirects all local drives silently).
- **RD Gateway (`MS-TSGU`) & Auto-Reconnect:** Full gateway support plus clean auto-reconnect UI banner with manual cancel/retry.
- **Native Auth & TLS Trust:** Windows SSPI SSO + OS Credential Manager/Keychain/Secret Service; interactive TLS certificate dialog displaying issuer, subject, validity, and SHA-256 fingerprint with opt-in TOFU pinning (`known_certs.toml`).
- **Windows Hyper-V `vmconnect`:** Connect directly to Hyper-V Enhanced Session VM consoles inside a regular RDPTab tab (using `native-sspi` current-user host auth on Windows).

### CLI Surface (`--json` & deterministic exit codes)
- `rdptab` — launch GUI (restoring sidebar/host library)
- `rdptab open <file.rdp>...` — open one or more `.rdp` files in tabs (reusing running instance via local IPC if open)
- `rdptab connect <host> [--user ...] [--gateway ...] [--vmconnect <vm-guid>]` — quick-connect straight to a tab
- `rdptab hosts list [--json]` — list configured hosts and discovered `.rdp` files
- `rdptab doctor [--json]` — probe GPU adapter/backend (DX12/Metal/Vulkan), H.264 decoder (Media Foundation/OpenH264), SSPI/CredMan availability, and config health

---

## 5. Phased V1 Implementation Slices

- [x] **Slice 1 — Workspace Skeleton, Core & GPU Proof-of-Concept:** Cargo workspace (`rdptab-core`, `rdptab-platform`, `rdptab-engine`, `rdptab-gpu`, `rdptab`), `winit` + `egui-wgpu` window with DX12/Metal/Vulkan verification, zero-swizzle `Bgra8Unorm` dirty-rect upload test, and `rdptab doctor --json`.
- [x] **Slice 2 — Single & Multi-Tab Live RDP Sessions:** Wire `ironrdp-client` (`rustls` + `native-sspi` on Windows, `parallel-graphics`, Media Foundation H.264 on Windows / OpenH264 elsewhere), multi-tab lifecycle, Quick Connect, interactive auth + OS credential store, TLS TOFU trust prompt, keyboard/mouse/cursor forwarding, and debounced dynamic resize.
- [x] **Slice 3 — Host Sidebar, `.rdp` Import & Tab Wall:** `hosts.toml` tree/groups, read-only `.rdp` folder watcher, `Ctrl+K` quick-switcher, live GPU **Tab Wall** grid, per-tab fullscreen + floating mini-bar, and smart keyboard grab chords.
- [x] **Slice 4 — Multi-Tab Channels & Windows Hyper-V VMConnect:** Active-tab clipboard & audio arbiter, per-tab mute/clipboard toggles, live `rdpdr` folder sharing, RD Gateway (`MS-TSGU`), auto-reconnect UX, and Windows Hyper-V `vmconnect` tabs.
- [x] **Slice 5 — Packaging, Cross-Platform CI & Polish:** GitHub Actions CI (`windows-latest`, `macos-latest`, `ubuntu-latest`), CodeQL (`build-mode: none`), `zizmor` pedantic workflow audit, OpenSSF Scorecard, Dependabot, and cross-platform release packaging (portable ZIP + WiX 7 MSI with Windows Defender gate on Windows, `.app`/DMG/`.tar.gz` on macOS, tarball + `.desktop`/AppStream metainfo on Linux x86_64 & ARM64) with `SHA256SUMS` + SLSA provenance (`actions/attest-build-provenance`).

---

## 6. Upstream IronRDP Contributor Workflow (`../IronRDP`)

RDPTab is designed to stay cleanly decoupled from IronRDP while making upstream bugfixes and enhancements effortless:
1. `Cargo.toml` pins `Devolutions/IronRDP` to a specific `rev` so CI and fresh clones are reproducible.
2. Keep a personal fork at `C:\source\IronRDP` (`origin` = `BlueBlock/IronRDP`, `upstream` = `Devolutions/IronRDP`, keeping `master` clean and branching per fix/feature).
3. Copy `.cargo/config.toml.example` → `.cargo/config.toml` (gitignored) and uncomment the crates you are modifying in `../IronRDP` to test live inside RDPTab.
4. Before submitting an upstream PR, run `cargo xtask ci -v` inside `C:\source\IronRDP` and follow IronRDP's `AGENTS.md` / `ARCHITECTURE.md` / `STYLE.md` conventions.

---

## 7. Deferred & Won't Do Decisions

| Item | Status | Why | Chosen Alternative | Revisit Trigger |
|---|---|---|---|---|
| Built-in encrypted password vault / cloud sync | **Won't Do** | High security liability and duplicates OS secret stores | Native Windows SSPI SSO + OS Credential Manager / Keychain / Secret Service | Never |
| `.rdp` file editor, `rdpsign.exe`, Win11 shell menu, GPO ADMX | **Won't Do** | Already cleanly scoped and maintained in companion tool `RdpCraft` | Read-only `.rdp` import/watch in RDPTab; launch `RdpCraft` for editing/signing | Never |
| SSH / VNC / Telnet / SFTP protocols | **Won't Do (v1)** | Dilutes focus and duplicates `mRemoteNG` / `Tabby` / `Windows Terminal` | Stay laser-focused on RDP + Hyper-V VMConnect | Only if a clean out-of-process plugin boundary is ever desired |
| Multi-monitor full-span across arbitrary physical monitors | **Deferred (v2)** | Adds window-management complexity to v1's single-window tabbed UX | Per-tab fullscreen + live Tab Wall in v1; `RdpCraft` + `mstsc.exe` for multi-mon span | After v1 ships, via detachable windows + `RdpInputEvent::MonitorLayout` |
| macOS VideoToolbox & Linux VAAPI EGFX decoders | **Deferred (v2 / Upstream PR)** | Not yet implemented in `ironrdp-egfx-native` | Media Foundation hardware decode on Windows + bundled OpenH264 on macOS/Linux in v1 | Contribute directly upstream to `Devolutions/IronRDP` `ironrdp-egfx-native` |
| `MS-RDPEUDP2` UDP transport enabled by default | **Deferred (Upstream PR)** | Upstream IronRDP issue `#2936` against Windows peers | TCP + EGFX H.264 default (excellent on LAN); opt-in flag once `#2936` is resolved | When IronRDP `#2936` lands upstream |
