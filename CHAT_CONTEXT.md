# LoomDesk chat handoff

**Checkpoint | 2026-12-08 | Windows desktop UI and sharing-window fix.** Extract `dist/desktop/LoomDesk-Windows-x64.zip` on both PCs and open **LoomDesk Desktop.exe**. The user tested the preceding portable version successfully on two physical PCs on a LAN and reported a disconnect when clicking the host sharing window from the viewer. The older output folder contains local test files, so the graphical build has its own output directory.

**To resume with another model**, open `G:\dev\LoomDesk` and paste the following, replacing the bracketed text.

> Read CHAT_CONTEXT.md in this workspace. Continue LoomDesk from the recorded checkpoint. My next task is [what you want done]. Update the checkpoint after the work, including tests run and anything still open.

## Product constraints

LoomDesk is an MIT-licensed remote desktop with a portable Rust core. The user prioritizes responsiveness, privacy, and direct communication without accounts, hosted discovery, STUN, TURN, or relays. Peers exchange their addresses and device cards out of band. A session needs a reachable network path. AnyDesk and Parsec are performance benchmarks for future comparison. [Roadmap and acceptance criteria](ROADMAP.md)

## What works today

- **Graphical workflow.** The red IBM Plex Mono interface opens in dark mode with a saved light-mode option. Connect, Share, Recent PCs and Settings expose attended sessions, the local monitor map, media, clipboard and file selection. The viewer copies a reusable public device code. The host returns a five-minute sealed invitation encrypted to that viewer. The viewer reviews the host fingerprint and the host must approve. Up to 20 approved peers are stored locally with public device details. Invitations, approval grants and file selections are not stored in this history.
- **Sharing-window interaction.** The native control window has a stable heap address from its first paint. QUIC processing has its own runtime threads. Remote button presses on the host's LoomDesk controls and remote key presses while those controls have focus are filtered. Local consent and stop controls remain available.

- **Identity and pairing.** `identity` exports a public device card. Windows DPAPI protects the private identity under the current user. Quinn and rustls authenticate both devices with TLS 1.3 and exact certificate checks. Invitations bind both devices and expire after five minutes. `listen` and `connect` remain available for a diagnostic message exchange.
- **Attended access.** `host` listens on a reachable UDP endpoint and writes an invitation file. `view` dials. The host sees the viewer fingerprint and has 60 seconds to allow or decline. Capture and input start only after approval. Either user can end the session. Focus loss and disconnect release remotely held controls.
- **Media.** A local FFmpeg process uses DXGI capture, NVENC H.264 or software VP8. The viewer decodes in software and fits one unrotated monitor into a window up to 1920×1080. Video uses a reliable QUIC stream, so packet loss can delay frames. Input travels on a separate ordered stream. `preview` runs the local encode/decode loop with timing output. [Two-PC commands and prerequisites](README.md#view-and-control-another-windows-pc)
- **Adaptive video.** QUIC statistics and video write delays drive six encoder bitrate and capture frame-rate levels. Changing levels starts a fresh stream at a keyframe and retains the viewer window. The viewer toolbar reports the target bitrate. A resumed session starts at the last selected level.
- **System audio.** The host approval prompt includes **Share system audio**. WASAPI captures the default playback device and the viewer plays Opus stereo through its default output. Audio uses encrypted datagrams. The viewer can pass `--mute`.
- **Reconnect.** After transport loss, the peers have up to 20 seconds to establish fresh mutual TLS and prove possession of a random continuation credential issued at approval. The credential stays in memory. The old invitation cannot resume the session. Explicit stop or process exit ends access. The host releases held input when fresh timestamp echoes stop. Install the milestone 4 binary on both PCs for desktop protocol version 3. Diagnostic pairing remains on its existing protocol.
- **Clipboard.** On the viewer, `--clipboard send|receive|both` requests directions. On the host, the corresponding boxes start unchecked. Windows Unicode text copied after approval travels over a dedicated reliable stream, up to 256 KiB of UTF-8 per update. Clipboard ownership suppresses echoes. Each connection starts from the current local sequence number so it does not export earlier clipboard contents.
- **Files.** Both commands accept repeated `--send-file PATH` and an optional `--receive-dir DIRECTORY`. The host can decline either direction. Sources and receive directories are chosen locally. Low-priority streams carry each offer, resume offset, data and final receipt. The receiver stages files in the chosen folder, verifies SHA-256 and publishes them without replacing existing names. Partials belong to the current approved session. A hard process kill may leave a temporary file. [Commands and limits](README.md#clipboard-and-file-transfers)

## Where to make changes

| Area | Entry points |
| --- | --- |
| Graphical dashboard, theme, settings and recent devices | [Shell.xaml](desktop/Shell.xaml) · [Layout.cs](desktop/Layout.cs) · [Engine.cs](desktop/Engine.cs) |
| Local desktop worker, invitation encryption and device codes | [gui.rs](crates/loomdesk/src/gui.rs) · [store.rs](crates/loomdesk/src/store.rs) |
| Device trust, invitations, consent handshake, QUIC teardown | [pairing.rs](crates/loomdesk-core/src/pairing.rs) |
| Video format and input wire messages | [desktop.rs](crates/loomdesk-core/src/desktop.rs) |
| CLI and Windows identity storage | [app.rs](crates/loomdesk/src/app.rs) · [store.rs](crates/loomdesk/src/store.rs) |
| Host/viewer streaming and local preview | [remote.rs](crates/loomdesk/src/remote.rs) · [video.rs](crates/loomdesk/src/video.rs) |
| System audio and video quality | [audio.rs](crates/loomdesk/src/audio.rs) · [quality.rs](crates/loomdesk/src/quality.rs) |
| Workflow negotiation, Windows clipboard and file transfers | [workflows.rs](crates/loomdesk/src/workflows.rs) · [clipboard.rs](crates/loomdesk/src/clipboard.rs) · [files.rs](crates/loomdesk/src/files.rs) |
| Approval, stop buttons, focus and input injection | [session_ui.rs](crates/loomdesk/src/session_ui.rs) · [input.rs](crates/loomdesk/src/input.rs) |

## Build and verification

Rebuild with `python packaging/windows/package.py --output dist/desktop` from the Windows x64 development shell. The packager compiles the WPF UI with Framework64 csc, bundles the Rust engine, FFmpeg, IBM Plex Mono and redistribution notices. The graphical smoke check, `powershell -NoProfile -File desktop/tests/gui_windows.ps1`, exercised both themes, two isolated device identities, a sealed invitation, native host approval, the first rendered frame, local stop and saved history. The earlier portable verification also exercised both NVENC and VP8 previews with FFmpeg off PATH.

The final ZIP's 14 entries matched the portable folder byte-for-byte. The GUI test also passed from a fresh extraction with only Windows system directories on PATH, including first frame, local stop and a fresh invitation from the recent viewer.

From the workspace root in PowerShell on the development PC:

```powershell
$env:Path = "$env:LOCALAPPDATA\LoomDesk\build-tools\winlibs-16.2.0-mingw64\bin;$env:Path"
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --release --workspace --locked
cargo build --release --locked
```

The executable is `target\release\loomdesk.exe`. Building libopus requires CMake. FFmpeg 9.1 full provides the media codecs and the `ffplay` motion fixture. Run the following commands separately on an unlocked test desktop with a default playback device.

```powershell
cargo test --release --locked -p loomdesk --bin loomdesk windows_audio_round_trip -- --ignored --nocapture
cargo test --release --locked --test attended_windows -- --ignored --nocapture
```

**Windows verification.** A test tone traversed WASAPI loopback, Opus and encrypted QUIC. A separate probe verified viewer playback through the actual Windows output. Two processes on one PC displayed a 2560×1440 desktop in a 1920×1080 viewer. With a downstream cap of 1.8 Mbps, the viewer displayed frames at a reduced target. After a 5.2-second outage, video and input resumed without another approval prompt. A held key was released during the outage and the host's decision to exclude audio persisted. Core tests rejected both the old invitation and an incorrect continuation credential. [Interactive test](crates/loomdesk/tests/attended_windows.rs) · [Run the checks](README.md#windows-session-checks)

The milestone 3 reference run reached a 900 kbps target and displayed a fresh frame 1.30 seconds after connectivity returned. Both peers expired the grant in a separate sustained-outage test.

**Milestone 4 tests.** The attended Windows test ran two CLI processes with distinct identities. During a 6 MiB host-to-viewer transfer it interrupted both network directions for 5.2 seconds. The host resumed from byte 16,384, and the viewer's file matched the source byte-for-byte. The test also checked reverse transfer, existing-file preservation, host approval defaults and input after reconnection. Release tests cover one-way and two-way Unicode clipboard messages over authenticated QUIC using separate in-memory clipboards, plus file hash rejection and duplicate completion receipts.

The optional native clipboard write/read test uses a new Windows window station to isolate it from the user's clipboard. This account's system-selected station already existed, and Windows denied creation of a separately named station. A real copy/paste between two Windows desktops is still unverified. [Windows test commands](README.md#windows-session-checks)

The graphical release passed formatting, Clippy with warnings denied, all 13 non-interactive release tests and the native attended Windows suite. The click regression pressed the host title bar for 3.3 seconds from the viewer, then clicked the panel body and the host's End session button through the video window. The session stayed active and the host ended it locally. The packaged UI test also issued a fresh invitation from Recent PCs and canceled it. A sealed invitation test exercised wrong-recipient and ciphertext-tampering rejection. The audio device test passed on the earlier release. Clipboard tests exercised Win32 global-memory buffers through the 256 KiB boundary and encrypted sync with independent clipboard fixtures.

## Remaining work

1. **Two-PC validation.** Run a 30-minute 1080p60 session on wired LAN and a session across separate networks. Check typing, scrolling, held keys and disconnect. Capture traffic with external services blocked. Prior testing had one PC and lacked PktMon driver access. [Network test procedure](README.md#two-network-validation)
2. **Frame pacing.** The milestone 1 local preview measured a 30.7 ms 95th-percentile submission interval on a GTX 1650 SUPER. The roadmap target is ≤25 ms. Physical input-to-photon latency and competitor comparisons remain unmeasured. [Reference measurements](README.md#reference-pc-results)
3. **Milestone 3 acceptance.** Measure transmitted bitrate, stalls, physical input latency and audio underruns under the roadmap's 20-to-5 Mbps WAN profile with imposed RTT and loss. Test IPv6 and gateway mapping on separate networks. Direct TCP fallback and manual hole-punching trials remain open.
4. **Remaining desktop workflows.** Exercise the graphical release on the two physical PCs, including clicks on the host's sharing window. Measure sustained interactive latency during file transfer and clipboard use. The GUI selects one unrotated output on the default graphics adapter. Simultaneous views, mixed-DPI hot-plug, durable unattended grants and platform ports remain open.

When refreshing this file, record the latest request, completed changes, exact verification and the next dependency. Keep private keys, invitation contents and session recordings out of the handoff.
