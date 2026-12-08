<p align="center">
  <img src="assets/icon.png" width="112" alt="LoomDesk app icon">
</p>

<h1 align="center">LoomDesk</h1>

<p align="center">
  <b>Direct, encrypted remote desktop for two Windows PCs.</b><br>
  Send an invitation, approve the viewer, and share your screen, keyboard, mouse and audio.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows_x64-BA3932" alt="Windows x64">
  <img src="https://img.shields.io/badge/core-Rust-BA3932" alt="Rust core">
  <img src="https://img.shields.io/badge/transport-QUIC_%2F_TLS_1.3-BA3932" alt="QUIC with TLS 1.3">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-BA3932" alt="MIT license"></a>
</p>

<p align="center">
  <a href="#quick-start"><b>Quick start</b></a> ·
  <a href="#how-it-connects">How it connects</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#troubleshooting">Troubleshooting</a> ·
  <a href="#building-from-source">Build</a>
</p>

<p align="center">
  <img src="assets/screenshots/loomdesk-dark.png" width="800" alt="LoomDesk in dark mode with Share this PC, View another PC and a map of the local monitors">
</p>

## Overview

LoomDesk lets someone at one Windows PC view and control a monitor on another. The same portable app runs on both machines. The host decides who gets access and can end the session at any time. Screen, audio, input and file traffic travel directly between the PCs. LoomDesk operates without an account, hosted directory or relay.

## Quick start

Extract the Windows x64 ZIP on both PCs. Keep the extracted files together and open **LoomDesk Desktop.exe** on each computer. The ZIP includes FFmpeg.

1. **On the PC you want to control**, choose **Create invitation** under **Share this PC**. Click **Copy invitation** and send it privately to the viewer.
2. **On the viewing PC**, paste the invitation into **View another PC** and click **Connect**.
3. **Back on the sharing PC**, review the request and click **Allow control**. On first contact, compare the fingerprint in the prompt with **Settings → Device identity** on the viewer.

Click **End session** on either PC to finish. For another session with a previously approved viewer, use **Recent PCs → Invite**.

## Features

| Feature | What you can do |
| --- | --- |
| Screen and input | Choose a monitor and control the host with your keyboard and mouse. Video bitrate and frame rate adapt as the connection changes. |
| System audio | Share the host’s playback audio with approval, or mute it on the viewer. |
| Clipboard | Allow text copy and paste in one or both directions for the session. |
| Files | Pick files to send and a folder to receive them. Interrupted transfers can resume within the session, and the receiver verifies each completed file with SHA-256. |
| Reconnection | After a brief interruption, the approved peer has up to 20 seconds to resume with the same permissions. |
| Desktop controls | Switch between dark and light themes, collapse the sidebar and inspect local displays before sharing. |

## How it connects

LoomDesk puts candidate addresses in the invitation and tries direct UDP connections. It can use a LAN address, a reachable global IPv6 address, or a temporary port mapping requested from a compatible router via PCP, NAT-PMP or UPnP.

If the viewer cannot reach the host, LoomDesk prepares a **return invitation** on the viewer. Send it back, open **Connect back** on the host’s waiting screen and paste it there. The host dials the viewer and still approves screen sharing locally. Across different networks, at least one usable direct path is required.

## Screenshots

| Light theme with collapsed sidebar | Session settings and monitor selection |
| --- | --- |
| [![Light-mode connections screen](assets/screenshots/loomdesk-light.png)](assets/screenshots/loomdesk-light.png) | [![Device identity, local displays and media settings](assets/screenshots/loomdesk-settings.png)](assets/screenshots/loomdesk-settings.png) |

## Requirements and limits

- Two x64 Windows PCs with logged-in, unlocked interactive desktops. Each session shares one unrotated monitor on the default graphics adapter.
- The host supports NVIDIA H.264 hardware encoding and a VP8 software fallback. Packaging includes the media tools for both ends.
- Access is attended. A new session requires a fresh invitation and host approval. Windows secure desktops and reserved system shortcuts remain under local control.

## Troubleshooting

| Symptom | What to do |
| --- | --- |
| The invitation expired | Create and send a fresh invitation. First-contact invitations last five minutes. |
| It works on Wi-Fi at home but fails across networks | Try the viewer’s return invitation. If you already have a reachable UDP endpoint, enter it under **Network → Advanced** as `IP:port` or `[IPv6]:port`. |
| Windows Firewall asks about LoomDesk | Allow the bundled `loomdesk.exe` on the network profile where you intend to receive connections. |
| An invitation to a recent PC opens on the wrong device | Send it to the selected viewer. Recent-PC invitations are encrypted for that device when its wrapping key is saved. |
| Video capture fails | Keep `ffmpeg.exe` beside `loomdesk.exe`. In Settings, try the local preview and the VP8 encoder. |

## Security

The peers authenticate with TLS 1.3 over QUIC. Windows DPAPI protects private device keys under the local Windows account. A first-contact invitation contains network addresses and a one-use secret, so share it privately. The short fingerprint in Settings is for identity verification. The host makes the final approval decision before the viewer receives screen or input access.

## Building from source

On a Windows x64 build machine, install stable Rust, CMake, a matching C compiler, the .NET Framework 4.x build tools and Python. Put the Gyan static FFmpeg distribution on PATH, then run:

```powershell
cargo test --release --workspace --locked
python packaging/windows/package.py --output dist/direct
```

The packager creates `dist/direct/LoomDesk-Windows-x64/` and `dist/direct/LoomDesk-Windows-x64.zip`.

| Project area | Contents |
| --- | --- |
| `crates/loomdesk-core/` | Device identity, invitations, pairing, transport and session grants |
| `crates/loomdesk/` | Windows capture, playback, input and file transfer |
| `desktop/` | WPF interface and graphical session tests |
| `packaging/windows/` | Portable Windows distribution and third-party notices |

For CLI examples, network tests and performance measurements, see the [Windows technical guide](WINDOWS.md). Planned features and acceptance criteria are in the [roadmap](ROADMAP.md).

## License

LoomDesk source is [MIT licensed](LICENSE). FFmpeg, the fonts and bundled dependencies carry their own licenses, included in the portable folder.
