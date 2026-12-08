use anyhow::{Context, Result, ensure};
use quinn::{RecvStream, SendStream};
use std::{
    cell::Cell,
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HGLOBAL, HWND},
    System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT},
    UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
};

const MAX_TEXT: usize = 256 * 1024;

trait TextClipboard {
    fn changed(&mut self) -> Result<Option<String>>;
    fn write(&mut self, value: &str) -> Result<bool>;
}

struct Native {
    owner: HWND,
    sequence: u32,
}
struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
impl Native {
    fn new() -> Result<Self> {
        // A stable, message-only owner is needed for EmptyClipboard/SetClipboardData.
        let owner = unsafe {
            CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        ensure!(!owner.is_null(), "cannot create clipboard owner");
        Ok(Self {
            owner,
            sequence: unsafe { GetClipboardSequenceNumber() },
        })
    }
    fn open(&self) -> Option<Open> {
        if unsafe { OpenClipboard(self.owner) } == 0 {
            None
        } else {
            Some(Open)
        }
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.owner);
        }
    }
}

// The clipboard owner keeps its HGLOBAL alive while the clipboard is open.
unsafe fn read_unicode(handle: HGLOBAL) -> Option<String> {
    unsafe {
        let bytes = GlobalSize(handle);
        let words = (bytes / 2).min(MAX_TEXT + 1);
        if words == 0 {
            return None;
        }
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return None;
        }
        let words = std::slice::from_raw_parts(data, words);
        let text = words
            .iter()
            .position(|&v| v == 0)
            .and_then(|end| String::from_utf16(&words[..end]).ok());
        GlobalUnlock(handle);
        text.filter(|s| s.len() <= MAX_TEXT)
    }
}

fn allocate_unicode(value: &str) -> Result<HGLOBAL> {
    let units: Vec<u16> = value.encode_utf16().chain([0]).collect();
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        ensure!(!handle.is_null(), "clipboard allocation failed");
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            GlobalFree(handle);
            anyhow::bail!("cannot lock clipboard allocation");
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), data, units.len());
        GlobalUnlock(handle);
        Ok(handle)
    }
}
impl TextClipboard for Native {
    fn changed(&mut self) -> Result<Option<String>> {
        if self.sequence == unsafe { GetClipboardSequenceNumber() } {
            return Ok(None);
        }
        let Some(_open) = self.open() else {
            return Ok(None);
        };
        unsafe {
            self.sequence = GetClipboardSequenceNumber();
            if GetClipboardOwner() == self.owner
                || IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT)) == 0
            {
                return Ok(None);
            }
            let handle = GetClipboardData(u32::from(CF_UNICODETEXT));
            if handle.is_null() {
                return Ok(None);
            }
            Ok(read_unicode(handle))
        }
    }
    fn write(&mut self, value: &str) -> Result<bool> {
        let Some(_open) = self.open() else {
            return Ok(false);
        };
        let handle = allocate_unicode(value)?;
        unsafe {
            if EmptyClipboard() == 0
                || SetClipboardData(u32::from(CF_UNICODETEXT), handle).is_null()
            {
                GlobalFree(handle);
                anyhow::bail!("Windows refused clipboard text");
            }
        }
        Ok(true)
    }
}

pub async fn run(
    send: SendStream,
    recv: RecvStream,
    outbound: bool,
    inbound: bool,
    host: bool,
) -> Result<()> {
    synchronize(Native::new()?, send, recv, outbound, inbound, host).await
}

// The role breaks ties if both users copy at the same logical time.
async fn synchronize<C: TextClipboard>(
    clip: C,
    mut send: SendStream,
    mut recv: RecvStream,
    outbound: bool,
    inbound: bool,
    host: bool,
) -> Result<()> {
    let clip = std::cell::RefCell::new(clip);
    let version = Cell::new((0u64, false));
    let transmit = async {
        if !outbound {
            std::future::pending::<()>().await;
        }
        let mut timer = tokio::time::interval(Duration::from_millis(100));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            timer.tick().await;
            let text = clip.borrow_mut().changed()?;
            if let Some(text) = text {
                let serial = version
                    .get()
                    .0
                    .checked_add(1)
                    .context("clipboard counter exhausted")?;
                version.set((serial, host));
                send.write_all(&serial.to_be_bytes()).await?;
                send.write_all(&(text.len() as u32).to_be_bytes()).await?;
                send.write_all(text.as_bytes()).await?;
            }
        }
    };
    let receive = async {
        if !inbound {
            std::future::pending::<()>().await;
        }
        loop {
            let mut header = [0; 12];
            recv.read_exact(&mut header).await?;
            let serial = u64::from_be_bytes(header[..8].try_into()?);
            let len = u32::from_be_bytes(header[8..].try_into()?) as usize;
            ensure!(
                len <= MAX_TEXT && serial != 0 && serial != u64::MAX,
                "invalid clipboard record"
            );
            let mut bytes = vec![0; len];
            recv.read_exact(&mut bytes).await?;
            let text = std::str::from_utf8(&bytes)?;
            ensure!(!text.contains('\0'), "invalid clipboard text");
            let incoming = (serial, !host);
            while incoming > version.get() {
                if clip.borrow_mut().write(text)? {
                    version.set(incoming);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };
    tokio::select! {result=transmit=>result,result=receive=>result}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_unicode_clipboard_buffers_round_trip() -> Result<()> {
        for text in [
            "".to_owned(),
            "নমস্কার 📋\r\n".to_owned(),
            "x".repeat(MAX_TEXT),
            "x".repeat(MAX_TEXT + 1),
        ] {
            let handle = allocate_unicode(&text)?;
            let decoded = unsafe { read_unicode(handle) };
            unsafe {
                GlobalFree(handle);
            }
            assert_eq!(decoded.as_ref(), (text.len() <= MAX_TEXT).then_some(&text));
        }
        Ok(())
    }
    use loomdesk_core::Workflows;
    use std::{cell::RefCell, rc::Rc};

    #[derive(Clone, Default)]
    struct LocalText {
        copy: Rc<RefCell<Option<String>>>,
        applied: Rc<RefCell<Vec<String>>>,
        polls: Rc<Cell<u32>>,
    }
    impl TextClipboard for LocalText {
        fn changed(&mut self) -> Result<Option<String>> {
            self.polls.set(self.polls.get() + 1);
            Ok(self.copy.take())
        }
        fn write(&mut self, text: &str) -> Result<bool> {
            self.applied.borrow_mut().push(text.to_owned());
            Ok(true)
        }
    }

    #[tokio::test]
    async fn syncs_approved_directions_on_encrypted_streams() -> Result<()> {
        for both in [false, true] {
            let rights = Workflows {
                clipboard_to_host: true,
                clipboard_to_viewer: both,
                ..Default::default()
            };
            let (host, viewer) = crate::workflows::tests::pair(rights, rights).await?;
            let ((hs, hr), (vs, vr)) = tokio::try_join!(
                host.workflow_channel(loomdesk_core::WorkflowChannel::Clipboard),
                viewer.workflow_channel(loomdesk_core::WorkflowChannel::Clipboard)
            )?;
            let a = LocalText::default();
            let b = LocalText::default();
            let exercise = async {
                b.copy.replace(Some("কপি 📋\r\nsecond line".into()));
                while a.applied.borrow().is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                a.copy.replace(Some("host copy".into()));
                tokio::time::sleep(Duration::from_millis(320)).await;
                assert_eq!(a.applied.borrow().as_slice(), ["কপি 📋\r\nsecond line"]);
                if both {
                    assert_eq!(b.applied.borrow().as_slice(), ["host copy"]);
                } else {
                    assert!(b.applied.borrow().is_empty());
                    assert_eq!(a.polls.get(), 0);
                }
                Ok::<_, anyhow::Error>(())
            };
            tokio::time::timeout(Duration::from_secs(3), async {
                tokio::select! {
                    r=synchronize(a.clone(),hs,hr,both,true,true)=>r,
                    r=synchronize(b.clone(),vs,vr,true,both,false)=>r,
                    r=exercise=>r,
                }
            })
            .await??;
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
#[ignore = "creates a private Windows window station to test the native clipboard"]
fn private_windows_clipboard() -> Result<()> {
    use windows_sys::Win32::System::StationsAndDesktops::*;
    const CHILD: &str = "LOOMDESK_PRIVATE_CLIPBOARD_TEST";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "clipboard::private_windows_clipboard",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()?;
        ensure!(status.success(), "isolated clipboard test failed");
        return Ok(());
    }
    // Only the child process changes station. Its station has its own clipboard.
    // Exit releases all station/desktop handles even if an assertion fails.
    unsafe {
        // Let Windows choose the noninteractive station name for this logon.
        // CREATE_ONLY ensures we can never use an existing station's clipboard.
        let mut station = CreateWindowStationW(
            null(),
            windows_sys::Win32::UI::WindowsAndMessaging::CWF_CREATE_ONLY,
            0x02000000,
            null(),
        );
        if station.is_null() {
            let name: Vec<u16> = format!("LoomDeskClipTest{}", std::process::id())
                .encode_utf16()
                .chain([0])
                .collect();
            station = CreateWindowStationW(
                name.as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::CWF_CREATE_ONLY,
                0x02000000,
                null(),
            );
        }
        ensure!(
            !station.is_null(),
            "cannot create private station: {}",
            std::io::Error::last_os_error()
        );
        ensure!(
            SetProcessWindowStation(station) != 0,
            "cannot select private station: {}",
            std::io::Error::last_os_error()
        );
        let desktop = CreateDesktopW(
            windows_sys::core::w!("ClipTest"),
            null(),
            null(),
            0,
            0x02000000,
            null(),
        );
        ensure!(
            !desktop.is_null() && SetThreadDesktop(desktop) != 0,
            "cannot select private desktop: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut external = Native::new()?;
    assert!(external.write("pre-session text")?);
    let mut clipboard = Native::new()?;
    assert_eq!(clipboard.changed()?, None);
    let text = "বাংলা 📋\r\nsecond line";
    assert!(external.write(text)?);
    assert_eq!(clipboard.changed()?.as_deref(), Some(text));
    assert_eq!(clipboard.changed()?, None);
    assert!(clipboard.write("remote text")?);
    assert_eq!(clipboard.changed()?, None);
    assert_eq!(external.changed()?.as_deref(), Some("remote text"));
    Ok(())
}
