use crate::input::INPUT_TAG;
use anyhow::{Context, Result, ensure};
use loomdesk_core::Workflows;
use loomdesk_core::desktop::{Input, Key};
use minifb::{Window, WindowOptions};
use std::{cell::RefCell, collections::VecDeque, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::*,
    UI::{
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, SetFocus},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub const BAR: usize = 40;
const ALLOW: usize = 101;
const END: usize = 102;
static LIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_light(on: bool) {
    LIGHT.store(on, std::sync::atomic::Ordering::Relaxed);
}
fn light() -> bool {
    LIGHT.load(std::sync::atomic::Ordering::Relaxed)
}
fn surface() -> u32 {
    if light() { 0xf6f5f3 } else { 0x171819 }
}
fn color(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

struct Paint {
    surface: HBRUSH,
    action: HBRUSH,
    regular: HFONT,
    bold: HFONT,
}
impl Paint {
    fn new() -> Self {
        static LOAD: std::sync::Once = std::sync::Once::new();
        LOAD.call_once(|| unsafe {
            for bytes in [
                include_bytes!("../assets/IBMPlexMono-Regular.ttf").as_slice(),
                include_bytes!("../assets/IBMPlexMono-Bold.ttf").as_slice(),
            ] {
                let mut count = 0;
                AddFontMemResourceEx(
                    bytes.as_ptr().cast(),
                    bytes.len() as u32,
                    std::ptr::null(),
                    &raw mut count,
                );
            }
        });
        unsafe {
            let font = |weight| {
                CreateFontW(
                    -13,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    windows_sys::core::w!("IBM Plex Mono"),
                )
            };
            Self {
                surface: CreateSolidBrush(color(surface())),
                action: CreateSolidBrush(color(if light() { 0xb1322b } else { 0xff685d })),
                regular: font(400),
                bold: font(700),
            }
        }
    }
}
impl Drop for Paint {
    fn drop(&mut self) {
        unsafe {
            for obj in [self.surface, self.action, self.regular, self.bold] {
                DeleteObject(obj);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Event {
    Allow,
    End,
    Input(Input),
}
struct Inbox {
    paint: Paint,
    events: RefCell<VecDeque<Event>>,
    // Physical client pixels, excluding the toolbar. Zero width denotes the host panel.
    image: (usize, usize),
    buttons: std::cell::Cell<u8>,
}
impl Inbox {
    fn push(&self, event: Event) {
        let mut q = self.events.borrow_mut();
        if q.len() >= 256 {
            q.clear();
            q.push_back(Event::End);
            return;
        }
        if let Event::Input(Input::Move(..)) = event
            && matches!(q.back(), Some(Event::Input(Input::Move(..))))
        {
            q.pop_back();
        }
        q.push_back(event);
    }
    fn pointer(&self, x: i32, y: i32, clamp: bool) -> bool {
        let (w, h) = self.image;
        let y = y - BAR as i32;
        if !clamp && (x < 0 || y < 0 || x >= w as i32 || y >= h as i32) {
            return false;
        }
        let norm = |v: i32, size: usize| {
            (i64::from(v.clamp(0, size as i32 - 1)) * 65535 / (size.max(2) - 1) as i64) as u16
        };
        self.push(Event::Input(Input::Move(norm(x, w), norm(y, h))));
        true
    }
}

// The boxed Inbox outlives the subclass. Win32 dispatches these messages on the
// window's own thread; no RefCell borrow is held across a reentrant Win32 call.
unsafe extern "system" fn events(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let inbox = unsafe { &*(data as *const Inbox) };
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => unsafe {
            SetBkColor(wp as HDC, color(surface()));
            SetTextColor(wp as HDC, color(if light() { 0x252729 } else { 0xf2f0ed }));
            return inbox.paint.surface as isize;
        },
        WM_DRAWITEM if lp != 0 => unsafe {
            let draw = &*(lp as *const windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT);
            let mut rect = draw.rcItem;
            let mut label = [0u16; 80];
            let n = GetWindowTextW(draw.hwndItem, label.as_mut_ptr(), 80);
            FillRect(draw.hDC, &rect, inbox.paint.action);
            let old = SelectObject(draw.hDC, inbox.paint.bold);
            SetBkMode(draw.hDC, TRANSPARENT as i32);
            SetTextColor(draw.hDC, color(if light() { 0xffffff } else { 0x191513 }));
            DrawTextW(
                draw.hDC,
                label.as_ptr(),
                n,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(draw.hDC, old);
            if draw.itemState & windows_sys::Win32::UI::Controls::ODS_FOCUS != 0 {
                InflateRect(&mut rect, -3, -3);
                DrawFocusRect(draw.hDC, &rect);
            }
            return 1;
        },
        WM_CLOSE | WM_DISPLAYCHANGE => {
            inbox.push(Event::End);
            return 0;
        }
        WM_COMMAND if wp >> 16 == BN_CLICKED as usize => {
            match wp & 0xffff {
                ALLOW => inbox.push(Event::Allow),
                END | 2 => inbox.push(Event::End), // IDCANCEL is generated by Escape in a dialog.
                _ => {}
            }
            return 0;
        }
        _ => {}
    }
    if inbox.image.0 > 0 && unsafe { GetMessageExtraInfo() } as usize != INPUT_TAG {
        let x = lp as i16 as i32;
        let y = (lp >> 16) as i16 as i32;
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP if wp > 0 && wp < 255 => {
                let key = Key {
                    vk: wp as u8,
                    scan: ((lp >> 16) & 127) as u8,
                    extended: lp & (1 << 24) != 0,
                };
                inbox.push(Event::Input(Input::Key(
                    key,
                    matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN),
                )));
                return 0;
            }
            WM_KILLFOCUS | WM_CANCELMODE => {
                inbox.buttons.set(0);
                if unsafe { GetCapture() } == hwnd {
                    unsafe {
                        ReleaseCapture();
                    }
                }
                inbox.push(Event::Input(Input::ReleaseAll));
            }
            WM_CAPTURECHANGED if inbox.buttons.replace(0) != 0 => {
                inbox.push(Event::Input(Input::ReleaseAll))
            }
            WM_MOUSEMOVE => {
                inbox.pointer(x, y, inbox.buttons.get() != 0);
                return 0;
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_LBUTTONUP
            | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => 0,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => 1,
                    WM_MBUTTONDOWN | WM_MBUTTONUP => 2,
                    _ if wp >> 16 == 1 => 3,
                    _ => 4,
                };
                let down = matches!(
                    msg,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                );
                let mask = 1 << button;
                let held = inbox.buttons.get();
                if (down || held & mask != 0) && inbox.pointer(x, y, held != 0) {
                    if down {
                        unsafe {
                            SetFocus(hwnd);
                            SetCapture(hwnd);
                        }
                        inbox.buttons.set(held | mask);
                    } else {
                        inbox.buttons.set(held & !mask);
                    }
                    inbox.push(Event::Input(Input::Button(button, down)));
                    if !down && inbox.buttons.get() == 0 {
                        unsafe {
                            ReleaseCapture();
                        }
                    }
                }
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let mut pos = POINT { x, y };
                if unsafe { ScreenToClient(hwnd, &mut pos) } != 0
                    && inbox.pointer(pos.x, pos.y, false)
                {
                    inbox.push(Event::Input(Input::Wheel(
                        (wp >> 16) as i16,
                        msg == WM_MOUSEHWHEEL,
                    )));
                }
                return 0;
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub struct Panel {
    // minifb stores its Rust Window address in GWLP_USERDATA during update.
    // Panel moves into the host/viewer session after its first repaint.
    win: Box<Window>,
    inbox: Box<Inbox>,
    // minifb's Win32 paint handler retains the submitted pointer until the next frame.
    pixels: Vec<u32>,
    width: usize,
    height: usize,
    label: HWND,
    allow: HWND,
    end: HWND,
    sound: HWND,
    workflow_checks: [HWND; 4],
}
impl Panel {
    fn open(title: &str, width: usize, height: usize, host: bool) -> Result<Self> {
        let mut win = Box::new(Window::new(
            title,
            width,
            height,
            WindowOptions {
                topmost: host,
                ..Default::default()
            },
        )?);
        win.set_target_fps(0);
        let inbox = Box::new(Inbox {
            paint: Paint::new(),
            events: Default::default(),
            image: if host { (0, 0) } else { (width, height - BAR) },
            buttons: 0.into(),
        });
        let hwnd = win.get_window_handle();
        unsafe {
            let dark = i32::from(!light());
            windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                20,
                (&raw const dark).cast(),
                4,
            );
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
            ensure!(
                SetWindowSubclass(hwnd, Some(events), 1, (&*inbox as *const Inbox) as usize) != 0,
                "install window controls"
            );
        }
        let mut panel = Self {
            win,
            inbox,
            width,
            height,
            pixels: vec![surface(); width * height],
            label: null_mut(),
            allow: null_mut(),
            end: null_mut(),
            sound: null_mut(),
            workflow_checks: [null_mut(); 4],
        };
        panel.repaint()?;
        Ok(panel)
    }
    fn child(&self, class: &str, text: &str, id: usize, rect: [i32; 4]) -> Result<HWND> {
        let [x, y, w, h] = rect;
        let child = unsafe {
            CreateWindowExW(
                0,
                wide(class).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD
                    | WS_VISIBLE
                    | if class == "BUTTON" { WS_TABSTOP } else { 0 }
                    | if (103..=107).contains(&id) {
                        BS_AUTOCHECKBOX as u32
                    } else if class == "BUTTON" {
                        BS_OWNERDRAW as u32
                    } else {
                        0
                    },
                x,
                y,
                w,
                h,
                self.win.get_window_handle(),
                id as _,
                null_mut(),
                std::ptr::null(),
            )
        };
        ensure!(!child.is_null(), "create {class} control");
        unsafe {
            if (103..=107).contains(&id) {
                windows_sys::Win32::UI::Controls::SetWindowTheme(
                    child,
                    windows_sys::core::w!(""),
                    windows_sys::core::w!(""),
                );
            }
            SendMessageW(child, WM_SETFONT, self.inbox.paint.regular as usize, 1);
        }
        Ok(child)
    }
    pub fn request(peer: &str, monitor: u32, available: Workflows) -> Result<Self> {
        let show_workflows = available != Workflows::default();
        let extra = if show_workflows { 64 } else { 0 };
        let mut p = Self::open("LoomDesk | Access request", 540, 197 + extra, true)?;
        let text = format!(
            "Allow this device to view monitor {monitor} and use your keyboard and mouse?\r\nApproval also covers reconnection for 20 seconds after a network drop.\r\n\r\nDevice SHA-256\r\n{}  {}",
            &peer[..32],
            &peer[32..]
        );
        p.label = p.child("STATIC", &text, 0, [14, 12, 516, 98])?;
        p.sound = p.child("BUTTON", "Share system audio", 103, [14, 106, 210, 28])?;
        unsafe {
            SendMessageW(p.sound, BM_SETCHECK, 1, 0);
        }
        if show_workflows {
            for (i, (label, enabled)) in [
                (
                    "Receive clipboard text from viewer",
                    available.clipboard_to_host,
                ),
                (
                    "Send clipboard text to viewer",
                    available.clipboard_to_viewer,
                ),
                ("Receive files in chosen folder", available.files_to_host),
                ("Send selected files to viewer", available.files_to_viewer),
            ]
            .into_iter()
            .enumerate()
            {
                let handle = p.child(
                    "BUTTON",
                    label,
                    104 + i,
                    [
                        14 + (i % 2) as i32 * 265,
                        138 + (i / 2) as i32 * 30,
                        260,
                        28,
                    ],
                )?;
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(
                        handle,
                        enabled.into(),
                    );
                    SendMessageW(handle, BM_SETCHECK, usize::from(enabled && i >= 2), 0);
                }
                p.workflow_checks[i] = handle;
            }
        }
        p.allow = p.child(
            "BUTTON",
            "Allow control",
            ALLOW,
            [280, 149 + extra as i32, 115, 31],
        )?;
        p.end = p.child("BUTTON", "Decline", END, [406, 149 + extra as i32, 110, 31])?;
        unsafe {
            SetFocus(p.end);
        }
        Ok(p)
    }
    pub fn audio_allowed(&self) -> bool {
        unsafe { SendMessageW(self.sound, BM_GETCHECK, 0, 0) == 1 }
    }
    pub fn allowed_workflows(&self) -> Workflows {
        let [
            clipboard_to_host,
            clipboard_to_viewer,
            files_to_host,
            files_to_viewer,
        ] = self
            .workflow_checks
            .map(|hwnd| !hwnd.is_null() && unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) == 1 });
        Workflows {
            clipboard_to_host,
            clipboard_to_viewer,
            files_to_host,
            files_to_viewer,
        }
    }
    pub fn sharing(&mut self, peer: &str, monitor: u32) {
        self.win.set_title("LoomDesk | Sharing this monitor");
        let text = format!(
            "Sharing monitor {monitor}. The connected device can use your keyboard and mouse.\r\n\r\nDevice SHA-256\r\n{}  {}",
            &peer[..32],
            &peer[32..]
        );
        unsafe {
            ShowWindow(self.allow, SW_HIDE);
            windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(self.sound, 0);
            for hwnd in self.workflow_checks.into_iter().filter(|h| !h.is_null()) {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(hwnd, 0);
            }
            SetWindowTextW(self.end, wide("End session").as_ptr());
            SetWindowTextW(self.label, wide(&text).as_ptr());
        }
    }
    pub fn reconnecting_viewer() -> Result<Self> {
        let mut p = Self::open("LoomDesk | Reconnecting", 420, 96, false)?;
        p.label = p.child(
            "STATIC",
            "Reconnecting to the approved host…",
            0,
            [14, 12, 380, 26],
        )?;
        p.end = p.child("BUTTON", "End session", END, [286, 46, 115, 31])?;
        Ok(p)
    }
    pub fn viewer(width: usize, height: usize) -> Result<Self> {
        let mut p = Self::open("LoomDesk | Remote desktop", width, height + BAR, false)?;
        p.label = p.child(
            "STATIC",
            "Waiting for the first frame",
            0,
            [10, 11, (width as i32 - 142).max(1), 22],
        )?;
        p.end = p.child(
            "BUTTON",
            "End session",
            END,
            [(width as i32 - 115).max(0), 4, 109, 31],
        )?;
        Ok(p)
    }
    pub fn status(&self, text: &str) {
        unsafe {
            SetWindowTextW(self.label, wide(text).as_ptr());
        }
    }
    pub fn poll(&mut self) -> VecDeque<Event> {
        if self.inbox.image.0 == 0 {
            // Give the host's native buttons dialog-style Tab and Enter navigation.
            // The viewer's keyboard messages instead belong to the remote desktop.
            let mut message = MSG::default();
            unsafe {
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if IsDialogMessageW(self.win.get_window_handle(), &message) == 0 {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
        self.win.update();
        if !self.win.is_open() {
            self.inbox.push(Event::End);
        }
        std::mem::take(&mut self.inbox.events.borrow_mut())
    }
    pub fn focused(&self) -> bool {
        unsafe { GetForegroundWindow() == self.win.get_window_handle() }
    }
    pub fn frame(&mut self, back: &mut Vec<u32>) -> Result<()> {
        back[..self.width * BAR].fill(surface());
        std::mem::swap(&mut self.pixels, back);
        self.repaint()
    }
    fn repaint(&mut self) -> Result<()> {
        self.win
            .update_with_buffer(&self.pixels, self.width, self.height)
            .context("paint session window")
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            RemoveWindowSubclass(self.win.get_window_handle(), Some(events), 1);
        }
    }
}
