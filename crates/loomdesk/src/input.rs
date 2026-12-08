use anyhow::{Context, Result, ensure};
use loomdesk_core::desktop::{Input, Key};
use std::collections::BTreeSet;
use windows::Win32::Graphics::Dxgi::{
    Common::DXGI_MODE_ROTATION_IDENTITY, CreateDXGIFactory1, DXGI_OUTPUT_DESC, IDXGIFactory1,
};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

// Ignore our own injected events if host and viewer share a Windows input desktop.
pub const INPUT_TAG: usize = 0x4c44_534b;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    name: [u16; 32],
    pub left: i32,
    pub top: i32,
    pub width: u16,
    pub height: u16,
}

impl Monitor {
    pub fn available() -> Result<Vec<(u32, Self)>> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let adapter = unsafe { factory.EnumAdapters1(0)? };
        let mut displays = Vec::new();
        for index in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(index) }) else {
                break;
            };
            if let Ok(m) = Self::from_desc(unsafe { output.GetDesc()? }) {
                displays.push((index, m));
            }
        }
        Ok(displays)
    }
    pub fn capture_output(index: u32) -> Result<Self> {
        // Match ddagrab's default D3D11 adapter and DXGI output index.
        let desc = unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            factory.EnumAdapters1(0)?.EnumOutputs(index)?.GetDesc()?
        };
        Self::from_desc(desc)
    }
    fn from_desc(desc: DXGI_OUTPUT_DESC) -> Result<Self> {
        ensure!(desc.AttachedToDesktop.as_bool(), "monitor is detached");
        ensure!(
            desc.Rotation == DXGI_MODE_ROTATION_IDENTITY,
            "rotated outputs are not supported for remote control yet"
        );
        let r = desc.DesktopCoordinates;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        ensure!(
            (1..=8192).contains(&width) && (1..=8192).contains(&height),
            "unsupported monitor dimensions"
        );
        Ok(Self {
            name: desc.DeviceName,
            left: r.left,
            top: r.top,
            width: width as u16,
            height: height as u16,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Key(Key),
    Button(u8),
}

pub struct Injector {
    monitor: Monitor,
    held: BTreeSet<Held>,
    pointer: Option<windows_sys::Win32::Foundation::POINT>,
    launcher_pid: Option<u32>,
}

fn mouse(flags: u32, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: INPUT_TAG,
            },
        },
    }
}

fn transition(held: Held, down: bool) -> INPUT {
    match held {
        Held::Key(k) => {
            let scanned = k.scan != 0 && k.vk != VK_PAUSE as u8;
            let flags = if scanned { KEYEVENTF_SCANCODE } else { 0 }
                | if k.extended { KEYEVENTF_EXTENDEDKEY } else { 0 }
                | if down { 0 } else { KEYEVENTF_KEYUP };
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: if scanned { 0 } else { k.vk.into() },
                        wScan: if scanned { k.scan.into() } else { 0 },
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: INPUT_TAG,
                    },
                },
            }
        }
        Held::Button(b) => {
            let (press, release, data) = match b {
                0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                3 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                _ => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
            };
            mouse(if down { press } else { release }, 0, 0, data)
        }
    }
}

fn inject(event: INPUT) -> Result<()> {
    if unsafe { SendInput(1, &event, size_of::<INPUT>() as i32) } == 1 {
        return Ok(());
    }
    Err(std::io::Error::last_os_error())
        .context("Windows rejected input to the interactive desktop")
}

fn absolute(pos: u16, origin: i32, size: u16, virtual_origin: i32, virtual_size: i32) -> i32 {
    let pixel =
        i64::from(origin - virtual_origin) + (i64::from(pos) * i64::from(size - 1) + 32767) / 65535;
    // Target the center of the corresponding pixel in the 65536-unit virtual desktop.
    ((2 * pixel + 1) * 32768 / i64::from(virtual_size.max(1))).clamp(0, 65535) as i32
}

impl Injector {
    pub fn new(monitor: Monitor) -> Self {
        Self {
            monitor,
            held: BTreeSet::new(),
            pointer: None,
            launcher_pid: std::env::var("LOOMDESK_DESKTOP_PID")
                .ok()
                .and_then(|pid| pid.parse().ok()),
        }
    }
    fn local_control(&self, hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid == std::process::id() || self.launcher_pid == Some(pid)
    }
    fn over_local_control(&self) -> bool {
        let mut point = windows_sys::Win32::Foundation::POINT::default();
        unsafe {
            (GetCursorPos(&mut point) != 0 && self.local_control(WindowFromPoint(point)))
                || self
                    .pointer
                    .is_some_and(|p| self.local_control(WindowFromPoint(p)))
        }
    }
    fn change(&mut self, control: Held, down: bool) -> Result<()> {
        if down
            && match control {
                Held::Button(_) => self.over_local_control(),
                Held::Key(_) => self.local_control(unsafe { GetForegroundWindow() }),
            }
        {
            return Ok(());
        }
        if !down && !self.held.contains(&control) {
            return Ok(());
        }
        ensure!(
            !down || self.held.len() < 261 || self.held.contains(&control),
            "too many simultaneous input controls"
        );
        inject(transition(control, down))?;
        if down {
            self.held.insert(control);
        } else {
            self.held.remove(&control);
        }
        Ok(())
    }
    fn release(&mut self) -> Result<()> {
        self.held
            .retain(|item| inject(transition(*item, false)).is_err());
        ensure!(
            self.held.is_empty(),
            "Windows refused to release a held control"
        );
        Ok(())
    }
    pub fn apply(&mut self, input: Input) -> Result<()> {
        match input {
            Input::Key(k, down) => self.change(Held::Key(k), down),
            Input::Button(b, down) => self.change(Held::Button(b), down),
            Input::ReleaseAll => self.release(),
            Input::Wheel(delta, horizontal) => inject(mouse(
                if horizontal {
                    MOUSEEVENTF_HWHEEL
                } else {
                    MOUSEEVENTF_WHEEL
                },
                0,
                0,
                i32::from(delta) as u32,
            )),
            Input::Move(x, y) => {
                let m = self.monitor;
                self.pointer = Some(windows_sys::Win32::Foundation::POINT {
                    x: m.left + ((i64::from(x) * i64::from(m.width - 1) + 32767) / 65535) as i32,
                    y: m.top + ((i64::from(y) * i64::from(m.height - 1) + 32767) / 65535) as i32,
                });
                let (dx, dy) = unsafe {
                    (
                        absolute(
                            x,
                            m.left,
                            m.width,
                            GetSystemMetrics(SM_XVIRTUALSCREEN),
                            GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        ),
                        absolute(
                            y,
                            m.top,
                            m.height,
                            GetSystemMetrics(SM_YVIRTUALSCREEN),
                            GetSystemMetrics(SM_CYVIRTUALSCREEN),
                        ),
                    )
                };
                inject(mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    dx,
                    dy,
                    0,
                ))
            }
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
