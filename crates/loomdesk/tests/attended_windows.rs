#![cfg(windows)]

use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};
use std::{
    fs::{self, File},
    path::Path,
    process::{Child, Command, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MAPVK_VK_TO_VSC_EX,
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, MapVirtualKeyW, SendInput,
            VK_F24, VK_LBUTTON, VK_MBUTTON,
        },
        WindowsAndMessaging::*,
    },
};

struct Process(Child);

// A loopback-only test fixture. Cap downstream traffic with a bounded delay
// queue, or discard both directions, without touching the machine's network.
struct TestLink {
    rate: Arc<AtomicU32>,
    task: Option<thread::JoinHandle<()>>,
}
impl TestLink {
    fn attach(invite: &Path) -> Result<Self> {
        let mut card: serde_json::Value = serde_json::from_slice(&fs::read(invite)?)?;
        let host: SocketAddr = card["address"]
            .as_str()
            .context("invitation address")?
            .parse()?;
        ensure!(host.ip().is_loopback(), "fixture requires a loopback host");
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        card["address"] = socket.local_addr()?.to_string().into();
        fs::write(invite, serde_json::to_vec(&card)?)?;
        socket.set_nonblocking(true)?;
        let rate = Arc::new(AtomicU32::new(20000));
        let state = rate.clone();
        let task = thread::spawn(move || {
            let mut peer = None;
            let mut wire = [0u8; 65536];
            let mut queue = VecDeque::<(Instant, Vec<u8>, SocketAddr)>::new();
            let mut next = Instant::now();
            loop {
                let kbps = state.load(Ordering::Relaxed);
                if kbps == u32::MAX {
                    return;
                }
                let now = Instant::now();
                if kbps == 0 {
                    queue.clear();
                    next = now;
                }
                while queue.front().is_some_and(|(time, ..)| *time <= now) {
                    let (_, bytes, target) = queue.pop_front().unwrap();
                    let _ = socket.send_to(&bytes, target);
                }
                for _ in 0..100 {
                    let Ok((n, from)) = socket.recv_from(&mut wire) else {
                        break;
                    };
                    if kbps == 0 {
                        continue;
                    }
                    if from == host {
                        if let Some(target) = peer
                            && next.saturating_duration_since(now) < Duration::from_millis(120)
                        {
                            next = next.max(now)
                                + Duration::from_nanos(n as u64 * 8_000_000 / u64::from(kbps));
                            queue.push_back((next, wire[..n].to_vec(), target));
                        }
                    } else if from.ip().is_loopback() {
                        peer = Some(from);
                        let _ = socket.send_to(&wire[..n], host);
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
        Ok(Self {
            rate,
            task: Some(task),
        })
    }
}
impl Drop for TestLink {
    fn drop(&mut self) {
        self.rate.store(u32::MAX, Ordering::Relaxed);
        if let Some(t) = self.task.take() {
            let _ = t.join();
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn launch(root: &Path, profile: &str, args: &[&str]) -> Result<Process> {
    let log = File::create(root.join(format!("{profile}.log")))?;
    Ok(Process(
        Command::new(env!("CARGO_BIN_EXE_loomdesk"))
            .current_dir(root)
            .args(["--state-dir", profile])
            .args(args)
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?,
    ))
}
fn until(ready: impl FnMut() -> bool, what: &str) -> Result<()> {
    within(Duration::from_secs(15), ready, what)
}
fn within(limit: Duration, mut ready: impl FnMut() -> bool, what: &str) -> Result<()> {
    let end = Instant::now() + limit;
    while !ready() {
        ensure!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}
fn find(pid: u32, title: &str) -> HWND {
    let title: Vec<_> = title.encode_utf16().chain([0]).collect();
    let mut hwnd = null_mut();
    loop {
        hwnd = unsafe { FindWindowExW(null_mut(), hwnd, null(), title.as_ptr()) };
        if hwnd.is_null() {
            return hwnd;
        }
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut owner);
        }
        if owner == pid {
            return hwnd;
        }
    }
}
fn click(hwnd: HWND, id: i32) -> Result<()> {
    until(
        || unsafe { !GetDlgItem(hwnd, id).is_null() },
        "native button creation",
    )?;
    let button = unsafe { GetDlgItem(hwnd, id) };
    ensure!(!button.is_null(), "button {id} missing");
    ensure!(
        unsafe { SendMessageTimeoutW(button, BM_CLICK, 0, 0, SMTO_ABORTIFHUNG, 2000, null_mut()) }
            != 0,
        "button click timed out"
    );
    Ok(())
}
fn down(key: u16) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}
fn toolbar_text(view: HWND) -> String {
    let label = unsafe { GetDlgItem(view, 0) };
    let mut text = [0u16; 160];
    let mut len = 0;
    unsafe {
        SendMessageTimeoutW(
            label,
            WM_GETTEXT,
            text.len(),
            text.as_mut_ptr() as isize,
            SMTO_ABORTIFHUNG,
            200,
            &mut len,
        );
    }
    String::from_utf16_lossy(&text[..len.min(text.len())])
}
fn post(hwnd: HWND, msg: u32, w: usize, l: isize) -> Result<()> {
    ensure!(
        unsafe { PostMessageW(hwnd, msg, w, l) } != 0,
        "post fixture event"
    );
    Ok(())
}

// Directed window messages simulate viewer actions. The only injected key is F24.
// Perform the mouse test strictly inside the foreground fixture's own client area.
fn exercise_input(hwnd: HWND) -> Result<()> {
    unsafe {
        SetForegroundWindow(hwnd);
    }
    // Windows can decline foreground activation by a background test runner.
    // Click only an uncovered, noninteractive pixel of this viewer's local toolbar.
    if unsafe { GetForegroundWindow() } != hwnd {
        ensure!(
            unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            } != 0,
            "show test viewer"
        );
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut rect);
        }
        let p = (8..rect.right - 120)
            .step_by(24)
            .find_map(|x| {
                let mut p = POINT { x, y: 2 };
                unsafe {
                    ClientToScreen(hwnd, &mut p);
                }
                (unsafe { WindowFromPoint(p) } == hwnd).then_some(p)
            })
            .context("test viewer toolbar is covered")?;
        ensure!(
            !down(VK_LBUTTON) && unsafe { SetCursorPos(p.x, p.y) } != 0,
            "cannot activate test toolbar"
        );
        let mut current = POINT::default();
        unsafe {
            GetCursorPos(&mut current);
        }
        ensure!(
            current.x == p.x && current.y == p.y && unsafe { WindowFromPoint(current) } == hwnd,
            "toolbar target changed"
        );
        let inputs = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        ensure!(
            unsafe { SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32) } == 2,
            "activate test viewer"
        );
    }
    until(
        || unsafe { GetForegroundWindow() == hwnd },
        "fixture viewer foreground",
    )?;
    ensure!(
        !down(VK_F24) && !down(VK_MBUTTON),
        "test input already held"
    );
    let scan = unsafe { MapVirtualKeyW(u32::from(VK_F24), MAPVK_VK_TO_VSC_EX) };
    let key_data = 1 | (((scan & 0xff) as isize) << 16);
    post(hwnd, WM_KEYDOWN, VK_F24 as usize, key_data)?;
    until(|| down(VK_F24), "remote F24 press")?;
    post(hwnd, WM_KILLFOCUS, 0, 0)?;
    until(|| !down(VK_F24), "key release on viewer focus loss")?;
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut rect);
    }
    let mut target = POINT {
        x: rect.right / 2,
        y: rect.bottom / 2,
    };
    unsafe {
        ClientToScreen(hwnd, &mut target);
    }
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    ensure!(
        unsafe { WindowFromPoint(target) } == hwnd
            && target.x >= 0
            && target.x < sw
            && target.y >= 0
            && target.y < sh,
        "pointer target must be on the primary monitor inside the test viewer"
    );
    let x = (i64::from(target.x) * i64::from(rect.right - 1) / i64::from(sw - 1)) as isize;
    let y = (i64::from(target.y) * i64::from(rect.bottom - 41) / i64::from(sh - 1)) as isize + 40;
    let point = x | (y << 16);
    post(hwnd, WM_MOUSEMOVE, 0, point)?;
    until(
        || {
            let mut p = POINT::default();
            unsafe {
                GetCursorPos(&mut p);
            }
            (p.x - target.x).abs() <= 4 && (p.y - target.y).abs() <= 4
        },
        "remote pointer position",
    )?;
    ensure!(
        unsafe { GetForegroundWindow() == hwnd && WindowFromPoint(target) == hwnd },
        "fixture lost focus"
    );
    post(hwnd, WM_MBUTTONDOWN, 0, point)?;
    until(|| down(VK_MBUTTON), "remote middle button press")?;
    post(hwnd, WM_MBUTTONUP, 0, point)?;
    until(|| !down(VK_MBUTTON), "remote middle button release")?;
    post(hwnd, WM_KEYDOWN, VK_F24 as usize, key_data)?;
    until(|| down(VK_F24), "held key before disconnect")
}

// Hit the host panel through the viewer's normal pointer protocol. In
// particular, a held remote click on the title bar must never start a Win32
// modal move loop on the thread that receives the remote button-up.
fn clicks_on_sharing_panel(view: HWND, host: HWND) -> Result<()> {
    let mut panel = RECT::default();
    let mut viewer = RECT::default();
    let mut end = RECT::default();
    unsafe {
        ensure!(
            SetWindowPos(
                host,
                HWND_TOPMOST,
                64,
                64,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE
            ) != 0
        );
        ensure!(GetWindowRect(host, &mut panel) != 0 && GetClientRect(view, &mut viewer) != 0);
        ensure!(GetWindowRect(GetDlgItem(host, 102), &mut end) != 0);
    }
    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    for (x, y, hold) in [
        (panel.left + 110, panel.top + 14, 3300),
        (panel.left + 80, panel.top + 80, 100),
        ((end.left + end.right) / 2, (end.top + end.bottom) / 2, 100),
    ] {
        let under = unsafe { WindowFromPoint(POINT { x, y }) };
        ensure!(
            unsafe { GetAncestor(under, GA_ROOT) } == host,
            "fixture target is covered"
        );
        let vx = (i64::from(x) * i64::from(viewer.right - 1) / i64::from(width - 1)) as isize;
        let vy =
            (i64::from(y) * i64::from(viewer.bottom - 41) / i64::from(height - 1)) as isize + 40;
        let point = vx | (vy << 16);
        post(view, WM_MOUSEMOVE, 0, point)?;
        let reached = || {
            let mut p = POINT::default();
            unsafe {
                GetCursorPos(&mut p);
            }
            (p.x - x).abs() < 4 && (p.y - y).abs() < 4
        };
        until(reached, "remote pointer on host controls")?;
        post(view, WM_LBUTTONDOWN, 1, point)?;
        thread::sleep(Duration::from_millis(hold));
        ensure!(!down(VK_LBUTTON), "host control received an injected press");
        post(view, WM_LBUTTONUP, 0, point)?;
        ensure!(
            unsafe { IsWindow(host) } != 0 && toolbar_text(view).contains("kbps"),
            "sharing session ended"
        );
    }
    Ok(())
}

#[test]
#[ignore = "opens local interactive windows and tests foreground input; run on an unlocked test desktop"]
fn native_approval_video_input_and_stop() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    for p in ["host", "viewer"] {
        ensure!(
            launch(root, p, &["identity", "--out", &format!("{p}.card")])?
                .0
                .wait()?
                .success()
        );
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Case {
        Decline,
        HostStops,
        ViewerStops,
        ViewerLost,
        NetworkDrop,
        GraceExpires,
        TransferResume,
    }
    use Case::*;
    for (i, case) in [
        Decline,
        TransferResume,
        HostStops,
        ViewerStops,
        ViewerLost,
        NetworkDrop,
        GraceExpires,
    ]
    .into_iter()
    .enumerate()
    {
        let encoder = if case == ViewerStops { "vp8" } else { "auto" };
        let invite = format!("test{i}.invite");
        let mut host_args = vec![
            "host",
            "--peer",
            "viewer.card",
            "--bind",
            "127.0.0.1:0",
            "--invite-out",
            &invite,
            "--encoder",
            encoder,
            "--fps",
            if case == HostStops { "60" } else { "30" },
        ];
        let mut view_args = vec!["view", "--mute", "--peer", "host.card", "--invite", &invite];
        let file_case = case == TransferResume;
        if file_case {
            fs::create_dir(root.join("downloads"))?;
            fs::create_dir(root.join("uploads"))?;
            let payload: Vec<u8> = (0..6 * 1024 * 1024usize)
                .map(|i| (i.wrapping_mul(53) ^ (i >> 9)) as u8)
                .collect();
            fs::write(root.join("large.bin"), payload)?;
            fs::write(root.join("reverse.bin"), b"reverse direction")?;
            fs::write(root.join("exists.txt"), b"offered bytes")?;
            fs::write(root.join("downloads/exists.txt"), b"keep original")?;
            host_args.extend([
                "--send-file",
                "large.bin",
                "--send-file",
                "exists.txt",
                "--receive-dir",
                "uploads",
            ]);
            view_args.extend([
                "--send-file",
                "reverse.bin",
                "--receive-dir",
                "downloads",
                "--clipboard",
                "both",
            ]);
        }
        let mut host = launch(root, "host", &host_args)?;
        until(|| root.join(&invite).exists(), "invitation")?;
        let link = if matches!(case, NetworkDrop | GraceExpires | TransferResume) {
            Some(TestLink::attach(&root.join(&invite))?)
        } else {
            None
        };
        if file_case {
            link.as_ref().unwrap().rate.store(5000, Ordering::Relaxed);
        }
        let mut view = launch(root, "viewer", &view_args)?;
        let request = || find(host.0.id(), "LoomDesk | Access request");
        let viewer_pid = view.0.id();
        let viewer = || find(viewer_pid, "LoomDesk | Remote desktop");
        let result = (|| -> Result<()> {
            until(|| !request().is_null(), "local approval prompt")?;
            ensure!(viewer().is_null(), "viewer opened before approval");
            if case == Decline {
                click(request(), 102)?;
            } else {
                if file_case {
                    until(
                        || unsafe { !GetDlgItem(request(), 102).is_null() },
                        "completed approval controls",
                    )?;
                    for id in [104, 105, 106, 107] {
                        let check = unsafe { GetDlgItem(request(), id) };
                        ensure!(
                            !check.is_null()
                                && unsafe { SendMessageW(check, BM_GETCHECK, 0, 0) }
                                    == isize::from(id >= 106),
                            "incorrect default for workflow control {id}"
                        );
                    }
                    ensure!(
                        fs::read_dir(root.join("uploads"))?.next().is_none(),
                        "preapproval upload"
                    );
                    ensure!(
                        fs::read_dir(root.join("downloads"))?.count() == 1,
                        "preapproval download"
                    );
                }
                if case == NetworkDrop {
                    click(request(), 103)?; // Exclude system audio from the approval.
                }
                click(request(), 101)?;
                if file_case {
                    let link = link.as_ref().unwrap();
                    until(
                        || {
                            fs::read_to_string(root.join("viewer.log"))
                                .unwrap_or_default()
                                .contains("Incoming file #1 received 16384 of")
                        },
                        "confirmed file progress",
                    )?;
                    link.rate.store(0, Ordering::Relaxed);
                    ensure!(
                        !root.join("downloads/large.bin").exists(),
                        "incomplete file published"
                    );
                    thread::sleep(Duration::from_millis(5200));
                    link.rate.store(20000, Ordering::Relaxed);
                }
                until(
                    || {
                        let log = fs::read_to_string(root.join("viewer.log")).unwrap_or_default();
                        let current = if file_case {
                            log.split_once("Approved session resumed.")
                                .map_or("", |(_, s)| s)
                        } else {
                            &log
                        };
                        current.contains("First remote frame displayed")
                    },
                    "remote frame",
                )?;
                let hwnd = viewer();
                ensure!(!hwnd.is_null());
                match case {
                    HostStops => {
                        until(
                            || toolbar_text(hwnd).contains(" fps"),
                            "viewer frame-rate statistics",
                        )?;
                        println!("Viewer toolbar: {}", toolbar_text(hwnd));
                        exercise_input(hwnd)?;
                        let panel = find(host.0.id(), "LoomDesk | Sharing this monitor");
                        clicks_on_sharing_panel(hwnd, panel)?;
                        ensure!(
                            !fs::read_to_string(root.join("host.log"))?
                                .contains("Connection interrupted")
                        );
                        click(panel, 102)?;
                    }
                    ViewerLost => {
                        exercise_input(hwnd)?;
                        view.0.kill()?;
                        until(|| !down(VK_F24), "held key release during interruption")?;
                        until(
                            || {
                                fs::read_to_string(root.join("host.log"))
                                    .unwrap_or_default()
                                    .contains("Connection interrupted")
                            },
                            "host reconnect wait",
                        )?;
                        click(find(host.0.id(), "LoomDesk | Sharing this monitor"), 102)?;
                    }
                    NetworkDrop => {
                        let link = link.as_ref().unwrap();
                        let motion = Process(
                            Command::new("ffplay")
                                .args([
                                    "-hide_banner",
                                    "-loglevel",
                                    "error",
                                    "-f",
                                    "lavfi",
                                    "-i",
                                    "testsrc2=size=960x540:rate=30",
                                    "-window_title",
                                    "LoomDesk bandwidth test",
                                    "-alwaysontop",
                                    "-t",
                                    "24",
                                    "-autoexit",
                                ])
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .spawn()?,
                        );
                        link.rate.store(1800, Ordering::Relaxed);
                        until(
                            || {
                                let status = toolbar_text(hwnd);
                                ["450", "900", "1800"]
                                    .iter()
                                    .any(|r| status.contains(&format!("|  {r} kbps")))
                            },
                            "reduced video bitrate on the viewer",
                        )?;
                        println!("Shaped link viewer: {}", toolbar_text(hwnd));
                        drop(motion);
                        exercise_input(hwnd)?;
                        link.rate.store(0, Ordering::Relaxed);
                        let cut = Instant::now();
                        until(|| !down(VK_F24), "held key release while the link is down")?;
                        ensure!(
                            cut.elapsed() < Duration::from_secs(3),
                            "input waited for the transport timeout"
                        );
                        thread::sleep(Duration::from_millis(5200).saturating_sub(cut.elapsed()));
                        link.rate.store(20000, Ordering::Relaxed);
                        let restored = Instant::now();
                        until(
                            || {
                                let log =
                                    fs::read_to_string(root.join("viewer.log")).unwrap_or_default();
                                log.split_once("Approved session resumed.")
                                    .is_some_and(|(_, s)| {
                                        s.contains("First remote frame displayed")
                                    })
                            },
                            "fresh desktop frame after reconnect",
                        )?;
                        ensure!(
                            restored.elapsed() < Duration::from_secs(5),
                            "too slow to recover video: {:?}",
                            restored.elapsed()
                        );
                        println!(
                            "Fresh frame after link restoration in {:?}",
                            restored.elapsed()
                        );
                        ensure!(request().is_null(), "unexpected second approval prompt");
                        ensure!(!down(VK_F24), "stale key replayed after reconnection");
                        exercise_input(viewer())?;
                        click(viewer(), 102)?;
                    }
                    ViewerStops => click(hwnd, 102)?,
                    TransferResume => {
                        let dest = root.join("downloads");
                        exercise_input(hwnd)?;
                        within(
                            Duration::from_secs(55),
                            || {
                                fs::read_to_string(root.join("host.log"))
                                    .unwrap_or_default()
                                    .contains("Outgoing file #2 declined")
                            },
                            "verified resumed file and conflict receipt",
                        )?;
                        ensure!(
                            fs::read(dest.join("large.bin"))? == fs::read(root.join("large.bin"))?
                        );
                        ensure!(
                            fs::read(root.join("uploads/reverse.bin"))? == b"reverse direction"
                        );
                        ensure!(fs::read(dest.join("exists.txt"))? == b"keep original");
                        ensure!(fs::read_dir(dest)?.count() == 2, "leftover partial file");
                        let log = fs::read_to_string(root.join("host.log"))?;
                        let offset = log
                            .lines()
                            .find(|line| line.starts_with("Resuming outgoing file #1 at byte "))
                            .context("file restarted from zero")?;
                        println!("{offset}");
                        ensure!(request().is_null(), "additional approval prompt");
                        until(|| !viewer().is_null(), "resumed viewer")?;
                        click(viewer(), 102)?;
                    }
                    GraceExpires => {
                        link.as_ref().unwrap().rate.store(0, Ordering::Relaxed);
                        let started = Instant::now();
                        within(
                            Duration::from_secs(32),
                            || {
                                ["host.log", "viewer.log"].iter().all(|file| {
                                    fs::read_to_string(root.join(file))
                                        .unwrap_or_default()
                                        .contains("reconnect window expired")
                                })
                            },
                            "both sides to expire the disconnected session",
                        )?;
                        ensure!(
                            started.elapsed() >= Duration::from_secs(20),
                            "approval expired early"
                        );
                    }
                    Decline => unreachable!(),
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            anyhow::bail!(
                "{e:#}\nHost: {}\nViewer: {}",
                fs::read_to_string(root.join("host.log"))?,
                fs::read_to_string(root.join("viewer.log"))?
            );
        }
        let stopping = Instant::now();
        until(
            || {
                host.0.try_wait().ok().flatten().is_some()
                    && view.0.try_wait().ok().flatten().is_some()
            },
            "both processes to exit",
        )?;
        ensure!(
            host.0.wait()?.success() == (case != GraceExpires) || case == ViewerLost,
            "{}",
            fs::read_to_string(root.join("host.log"))?
        );
        ensure!(
            view.0.wait()?.success()
                == matches!(case, HostStops | ViewerStops | NetworkDrop | TransferResume),
            "{}",
            fs::read_to_string(root.join("viewer.log"))?
        );
        if case == NetworkDrop {
            ensure!(
                !fs::read_to_string(root.join("host.log"))?
                    .contains("Sharing Windows system audio"),
                "audio exceeded the host's approval"
            );
        }
        if matches!(case, HostStops | ViewerLost | NetworkDrop) {
            until(|| !down(VK_F24), "host to release F24 on stop")?;
        }
        ensure!(
            case == ViewerLost || stopping.elapsed() < Duration::from_secs(5),
            "local stop took {:?}; peer may have timed out instead of receiving the close",
            stopping.elapsed()
        );
        println!(
            "{}",
            fs::read_to_string(root.join("viewer.log")).context("viewer log")?
        );
    }
    Ok(())
}
