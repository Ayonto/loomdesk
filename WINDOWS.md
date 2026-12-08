# LoomDesk

LoomDesk is an open-source remote desktop for Windows with a Rust core. The host can grant a known viewer access to one monitor, keyboard, mouse and optional system audio for a single session. Video, input and audio travel directly between the two authenticated devices over encrypted QUIC. [Development roadmap](ROADMAP.md)

## Copy LoomDesk to two Windows PCs

Extract the portable ZIP on both PCs and double-click **LoomDesk Desktop.exe**. Keep the extracted files together. The desktop uses the Windows .NET Framework WPF runtime, bundled IBM Plex Mono fonts, the Rust session engine and the included FFmpeg.

1. **On the PC being shared**, click **Create invitation**. Click **Copy invitation** and send it privately to the viewer.
2. **On the viewing PC**, paste it into **View another PC** and click **Connect**.
3. **On the sharing PC**, check the requesting device fingerprint against the viewer’s **Settings → Device identity** on first contact. Click **Allow control** to start.

Normally only one invitation changes hands. LoomDesk gathers active LAN and global IPv6 addresses, asks the local router for a temporary UDP mapping using PCP, NAT-PMP or UPnP when enabled, and tries the available addresses with overlapping connection attempts. The invitation carries the actual external UDP port the gateway returns. A Windows Firewall prompt may require local permission for the packaged `loomdesk.exe`.

If the host cannot be reached, the viewer prepares a **return invitation** bound to the original request. Copy it to the sharing PC and use **Connect back** in the still-open invitation. The host then dials the viewer and retains the approval decision. If both networks block direct traffic, open **Network → Advanced** to enter an existing reachable numeric `IP:port` or `[IPv6]:port`. A manual address overrides automatic discovery and uses the specified UDP port for listening. The app contacts peers and the local gateway directly, with no hosted directory, STUN service or relay.

**Invitation privacy.** The compact five-minute first-contact invitation (`LD2-`) contains candidate addresses, a pinned device fingerprint and a random one-use secret. Anyone who receives it can read those addresses and request access, so send it over a trusted channel. **Recent PCs → Invite** creates a recipient-encrypted invitation (`LDP2-`) for a previously approved peer with a saved wrapping key. A return invitation (`LDR2-`) is encrypted with a key derived from the original request and is usable only with that request. All desktop sessions use mutually authenticated TLS 1.3 and local approval. Private device keys stay protected by Windows DPAPI. Older recipient-encrypted `LD-I1-` invitations still open in the viewer. Use the updated build on both PCs for the compact workflow.

**Settings** includes identity verification, monitor selection, video, audio, clipboard, files and preview. The sidebar toggle beside the logo and the theme setting are saved locally.

The host's sharing window belongs to the person at that PC. It ignores remote clicks on its title bar, body and controls. The host can stop sharing there, and the viewer can stop from their own toolbar.

## Build on Windows

Use 64-bit stable Rust, CMake and a C compiler matching the Rust target. The Windows build compiles the bundled Opus library. For MSVC, install the Visual Studio C++ build tools and Windows SDK. For Windows GNU, put a full MinGW-w64 GCC toolchain on the shell's PATH. On the development PC used for this milestone, the following PowerShell command selects the compiler already installed for LoomDesk.

```powershell
$env:Path = "$env:LOCALAPPDATA\LoomDesk\build-tools\winlibs-16.2.0-mingw64\bin;$env:Path"
```

```powershell
cargo build --release --locked
cargo test --workspace --locked
.\target\release\loomdesk.exe --help
```

Preview and remote sessions first look for `ffmpeg.exe` beside `loomdesk.exe`, then fall back to PATH. The preview uses the `ddagrab` filter, loopback decoders (`-dec`), and either `h264_nvenc` or `libvpx`. Development used FFmpeg 9.1 full. Pairing runs without FFmpeg. [FFmpeg loopback decoders](https://ffmpeg.org/ffmpeg.html#Loopback-decoders) · [Desktop Duplication capture filter](https://ffmpeg.org/ffmpeg-filters.html#ddagrab)

To rebuild the graphical release from the source checkout, run `python packaging/windows/package.py --output dist/direct` on a Windows x64 build machine with the Rust build tools, .NET Framework 4.x and the Gyan static FFmpeg distribution. Use `--ffmpeg` to specify its `bin\ffmpeg.exe` when it is outside PATH. The script writes the copyable folder and ZIP under `dist\direct\`. Run `powershell -NoProfile -File desktop/tests/gui_windows.ps1` on an unlocked desktop to exercise the packaged interface with two temporary profiles.

## View and control another Windows PC

The following CLI workflow remains available for scripts and diagnostics. For the graphical workflow, use the steps above.

Install this release on both PCs. Its desktop protocol requires matching versions. Run the commands below from the executable's directory. The host needs FFmpeg with DXGI capture and either NVENC H.264 or libvpx VP8 encoding. The viewer needs FFmpeg with the H.264 and VP8 decoders. Both users need an unlocked, interactive Windows desktop.

1. On the computer to share, run `.\loomdesk.exe identity --out host.card`. On the viewer, run `.\loomdesk.exe identity --out viewer.card`. Exchange these **public** files over a trusted channel. Keep each private `device.dpapi` file on its own PC. Existing device cards work.
2. On the host, substitute its reachable numeric IP and UDP port for the example LAN address. If using an IPv4 port forward, advertise its external endpoint. On IPv6 use a bracketed address and bind to `[::]:45455`.

   ```powershell
   .\loomdesk.exe host --peer viewer.card --bind 0.0.0.0:45455 --advertise 192.168.1.50:45455 --invite-out desktop.invite
   ```

3. Transfer `desktop.invite` to the viewer and run the following command within five minutes.

   ```powershell
   .\loomdesk.exe view --peer host.card --invite desktop.invite
   ```

4. On the host, check the viewer fingerprint and the **Share system audio** checkbox, then choose **Allow control** or **Decline**. Clear the checkbox to share only screen and input. Closing the prompt or leaving it unanswered for 60 seconds declines the request. On the viewer, add `--mute` to the `view` command to disable local playback.
5. Click inside the viewer's desktop image to direct keyboard and mouse input to the host. The toolbar shows resolution, codec, displayed frame rate, target video bitrate and network round-trip time. Either person can click **End session** or close their session window. A new session requires a fresh invitation and host decision.

The host defaults to monitor 0, a 60 fps capture target and automatic NVENC/VP8 selection. Use `--monitor 1`, `--fps 30` or `--encoder vp8` on the host to change those choices. The viewer fits the image to its work area, up to 1920×1080. Pointer coordinates map to the selected monitor's physical pixels, including a monitor at a negative desktop origin. This version supports one unrotated output on the default adapter. Keyboard scan codes follow the host's keyboard layout. Windows handles secure desktops and reserved system shortcuts locally. [Windows input restrictions](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

### Audio, adaptive video and reconnection

- **System audio.** After approval, the host captures the default Windows playback device through WASAPI loopback. Opus encodes stereo at 48 kHz in 20 ms packets. QUIC datagrams carry audio with a small viewer jitter buffer and packet-loss concealment. If the audio device is unavailable, the session continues with screen and input.
- **Video quality.** The host samples QUIC traffic, packet loss, round-trip time and blocked video writes every 750 ms. Under pressure it lowers the encoder bitrate and frame-rate cap, keeping the monitor's pixel dimensions. It probes one step higher after eight healthy seconds. Targets range from 450 kbps to 12 Mbps. The viewer can briefly hold the previous image while the encoder starts a new stream with a keyframe. Video uses reliable streams, so packet loss can also delay frame delivery.
- **Brief interruptions.** The viewer dials the same host UDP endpoint automatically. After transport loss, the host allows up to 20 seconds to establish a fresh mutually authenticated connection. Only the approved viewer process holds the in-memory credential, and the original decision about audio still applies. The host releases held input when fresh heartbeats stop. Resumption starts with new media and input streams.
- **Ending access.** **End session** works while connected or waiting to reconnect. Ending on the host, closing the application or letting the grace period expire ends the grant. Restarting either process requires a fresh invitation and approval. While a link is down, a peer may show its reconnect window until its timer expires.

### Clipboard and file transfers

Install the milestone 4 build on **both** PCs. The desktop protocol is version 3. Existing identity cards still work. Use the usual `host` and `view` commands with the options below.

| Action | How to enable it |
| --- | --- |
| Send clipboard text from viewer to host | Add `--clipboard send` to `view`. The host checks **Receive clipboard text from viewer** in the approval prompt. |
| Send clipboard text from host to viewer | Add `--clipboard receive` to `view`. The host checks **Send clipboard text to viewer**. Use `--clipboard both` to request both directions. |
| Send one or more files | Add `--send-file PATH` on the sender, repeating it for each file. Add `--receive-dir DIRECTORY` on the receiver. The directory must already exist. The host can decline either direction in the approval prompt. |

For example, the host can offer a report and the viewer can request clipboard access in both directions. Replace the address and paths with local values.

```powershell
# Host
.\loomdesk.exe host --peer viewer.card --bind 0.0.0.0:45455 --advertise 192.168.1.50:45455 --invite-out desktop.invite --send-file "C:\Documents\report.pdf"

# Viewer, after receiving the invitation
.\loomdesk.exe view --peer host.card --invite desktop.invite --clipboard both --receive-dir "C:\Downloads"
```

Clipboard sync starts off. Once approved, it sends new plain-text copies up to 256 KiB of UTF-8. Copy the text again if it was already on the clipboard before approval or during a disconnect. Changes written by LoomDesk are suppressed on the return path. Pictures, rich text and clipboard file lists are outside this version.

The receiver stages each file in the chosen directory. After a brief interruption the sender continues from the receiver's confirmed offset. The receiver checks the SHA-256 digest before publishing the file under its original name. An existing name is skipped. Look in the local console for completion, skipped files or a resume offset. File traffic uses lower priority than input and video. Ending the session or letting its 20-second reconnect window expire discards partial transfers. A forced process termination can leave a `.loomdesk-*.part` file in the receive directory. Restarting requires a fresh approval and transfer.

### Windows session checks

`cargo test --workspace --locked` covers pairing, approval, reconnect credentials, audio packets, bitrate adaptation, clipboard directions, native Unicode buffers and file integrity. The following checks use the Windows audio device, native session windows and a private clipboard, respectively. The attended test uses `ffplay` to generate motion and exercises foreground keyboard and mouse input. The private clipboard test requires permission to create a fresh window station.

```powershell
cargo test --release --locked -p loomdesk --bin loomdesk windows_audio_round_trip -- --ignored --nocapture
cargo test --release --locked --test attended_windows -- --ignored --nocapture
cargo test --release --locked --bin loomdesk private_windows_clipboard -- --ignored --nocapture
```

On December 7, 2026, the Windows loopback tests displayed a 2560×1440 host desktop in a 1920×1080 viewer and exercised approval, decline, both codecs, keyboard and mouse input, and stopping from either computer. The audio test detected its probe after capture and encrypted transmission and again through the viewer's Windows playback device.

In the milestone 4 attended test, the link went down for 5.2 seconds while the host was sending a 6 MiB file. After reconnection the sender continued from byte 16,384, the destination matched the source byte-for-byte, and a reverse-direction file also arrived. An existing destination retained its original contents.

In the milestone 3 reference run, a simulated downstream drop from 20 to 1.8 Mbps reduced the viewer's video target to 900 kbps. After a 5.2-second outage, a fresh frame appeared 1.30 seconds after connectivity returned. The host released the held key during the outage and accepted fresh input after reconnection. The user subsequently reported successful LAN use on two physical PCs with the earlier portable release. The graphical release has passed an automated two-profile Windows session, including a fresh invitation from Recent PCs. Two-PC validation of the new UI, sustained frame pacing and latency under WAN loss remain open.

## Test pairing with a message

The examples use PowerShell from the directory containing `loomdesk.exe`. Start in the interactive account that will own each device identity. The first identity command creates its private key under `%LOCALAPPDATA%\LoomDesk\device.dpapi`, protected by Windows current-user DPAPI. Later commands reuse it. Use the global `--state-dir` option to create a separate test device.

1. On PC A, run `.\loomdesk.exe identity --out a.card`. On PC B, run `.\loomdesk.exe identity --out b.card`. Exchange the public cards in person or through an authenticated channel. Each identity command prints the SHA-256 fingerprint of its certificate. Each peer command prints the fingerprint it trusts.
2. Choose the reachable computer as the listener. On A, substitute its reachable **numeric address and UDP port** for the documentation address in the example. With NAT, advertise the external mapping. On a LAN, advertise A's LAN address. For IPv6, use `--bind '[::]:45455'` and a bracketed IPv6 endpoint. The listener waits up to five minutes.

   ```powershell
   .\loomdesk.exe listen --peer b.card --bind 0.0.0.0:45455 --advertise 192.0.2.10:45455 --invite-out a.invite
   ```

3. Give B the invitation, then send the test message from B.

   ```powershell
   .\loomdesk.exe connect --peer a.card --invite a.invite --message "Hello from PC B"
   ```

   A prints the authenticated message. B prints an authenticated receipt. The listener exits after one accepted request. A new session needs a new invitation and a fresh output filename. To reverse direction, run `listen` on B using A's card and `connect` on A using B's card.

Quinn and rustls negotiate TLS 1.3 with mandatory client authentication and a versioned LoomDesk ALPN. Each side uses the supplied peer certificate as its only trust anchor and checks the exact peer leaf. The invitation binds both fingerprints, an expiry, one endpoint and a random 256-bit single-use value. Both peers must have reasonably accurate clocks. The listener owns expiry and the single-use state. The TLS name `loomdesk.invalid` is an internal certificate identifier. The socket dials the numeric address directly. LoomDesk leaves router mappings and Windows Firewall rules under the owner's control.

## Preview a monitor locally

```powershell
.\loomdesk.exe preview
.\loomdesk.exe preview --monitor 0 --encoder nvenc --fps 60 --frames 600
.\loomdesk.exe preview --monitor 0 --encoder vp8 --fps 30 --frames 60
```

Press **Escape** or close the preview to stop. The monitor index selects an output on the default DXGI adapter. Run in an unlocked interactive desktop. A preview on its own captured monitor will appear inside itself.

Rust starts a local FFmpeg child and consumes its decoded frames through an anonymous pipe. The NVIDIA path passes a D3D11 surface to NVENC at native desktop resolution. The VP8 path downloads the surface, converts to YUV and uses libvpx in real-time mode. Automatic selection tries VP8 when NVENC fails before its first displayed frame. Both paths decode compressed packets in software, scale and letterbox to 960×540, and present BGRA pixels in a native Win32 window. Two reusable Rust buffers bound the frame handoff. The displayed buffer stays valid until the next submission. Frames stay in memory.

The timing summary includes DXGI timestamp intervals, codec timings, decoded-frame pipe reads and window submissions. Codec-stage percentiles use the entries FFmpeg reports in its diagnostic log. The sample count shows when that log omits a stage. Capture cadence includes repeated desktop frames. Window submission measures work up to the Win32 call returning. Measuring physical display latency requires an external instrument.

## Milestone 1 acceptance

The Windows integration test starts two real CLI processes with temporary, independently generated DPAPI identities. It reopens an identity from disk and reverses dialing direction across IPv4 and IPv6 loopback. The core test exercises an untrusted client certificate, an unexpected listener certificate, an expired invitation, a wrong nonce and successful pairing after rejected attempts.

### Reference PC results

Measured on December 7, 2026, with the release build on Windows 11 Pro build 26300, a Ryzen 5 3500X, a GeForce GTX 1650 SUPER, display driver 32.0.16.1088 and FFmpeg 9.1. The H.264 run captured the 2560×1440 desktop and submitted all 600 decoded frames to the 960×540 window. The mean submission rate between the first and last frame was 60.2 fps. A separate VP8 run at a requested 30 fps submitted all 60 frames. Closing the live window also stopped the FFmpeg child.

| H.264 / NVENC, 60 fps requested | Median | 95th percentile |
| --- | ---: | ---: |
| DXGI frame timestamp interval | 15.7 ms | 30.6 ms |
| H.264 encode | 3.6 ms | 3.9 ms |
| H.264 software decode | 3.3 ms | 3.6 ms |
| Preview scale and color conversion | 1.1 ms | 1.3 ms |
| From capture output to decoded BGRA mux input | 8.6 ms | 9.4 ms |
| BGRA pipe read after the first byte | 0.5 ms | 0.8 ms |
| Window submission | 0.4 ms | 0.5 ms |
| Interval between window submissions | 15.6 ms | 30.7 ms |

The largest median codec cost here was encoding. The longest recurring timing gap was already visible in capture cadence and carried through to presentation. The 30.7 ms tail exceeds the roadmap's 25 ms frame-interval target. The preview transfers 2,073,600 decoded bytes per frame across the process pipe and presents them through Win32 GDI. NVENC receives the captured GPU surface directly. The software VP8 path adds a GPU-to-CPU download before encoding. Driver-internal copies and physical display scanout need separate instrumentation.

### Two-network validation

The recorded pairing results cover one machine. The current session lacks a second authorized PC on another network and Windows denied access to the PktMon driver. The external-service-blocked packet trace and real two-network checks remain open.

For the two-network acceptance test, place one PC on each of two routed test networks. At the test gateway, permit the two peer endpoints to exchange the configured UDP traffic and block external services. Capture traffic on both test interfaces through the full pairing exchange, record the peer addresses and port, then repeat with the other computer listening. Inspect the entire capture for unexpected destinations and verify that the test message is absent from packet payloads. The test requires a route in each tested direction, which may require changing which router has a port mapping. Keep traces local since they reveal endpoint addresses.

## License

LoomDesk source is available under the [MIT license](LICENSE). The separately installed FFmpeg distribution and its codecs carry their own license terms.
