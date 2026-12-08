use crate::{
    remote, store,
    video::Encoder,
    workflows::{ClipboardMode, DesktopWorkflows, FileOptions},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use crypto_box::{PublicKey, SecretKey, aead::OsRng};
use loomdesk_core::{DeviceCard, Identity, Invitation, Listener, view_with_workflows};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Read, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

const DEVICE: &str = "LD-D1-";
const INVITE: &str = "LD-I1-";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    name: String,
    card: DeviceCard,
    wrapping: [u8; 32],
}
impl Device {
    fn code(&self) -> Result<String> {
        Ok(format!("{DEVICE}{}", B64.encode(serde_json::to_vec(self)?)))
    }
    fn parse(code: &str) -> Result<Self> {
        let device: Self =
            serde_json::from_slice(&decode(code, DEVICE)?).context("Invalid device code")?;
        device.validate()?;
        Ok(device)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 128
                && !self.name.chars().any(char::is_control),
            "Invalid device name"
        );
        self.card.fingerprint()?;
        Ok(())
    }
    fn details(&self) -> Result<Value> {
        Ok(json!({"name":self.name,"fingerprint":self.card.fingerprint()?,"code":self.code()?}))
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    host: Device,
    invite: Invitation,
}

fn decode(text: &str, prefix: &str) -> Result<Vec<u8>> {
    ensure!(text.len() <= 24_000, "Connection code is too long");
    let payload = text
        .trim()
        .strip_prefix(prefix)
        .context(if prefix == DEVICE {
            "Paste a LoomDesk device code (LD-D1)."
        } else {
            "Paste a LoomDesk invitation (LD-I1)."
        })?;
    B64.decode(payload)
        .context("Incomplete or invalid connection code")
}
fn seal(recipient: &Device, host: &Device, invite: &Invitation) -> Result<String> {
    let bytes = serde_json::to_vec(&json!({"host":host,"invite":invite}))?;
    let ciphertext = PublicKey::from(recipient.wrapping)
        .seal(&mut OsRng, &bytes)
        .map_err(|_| anyhow::anyhow!("Could not encrypt invitation"))?;
    Ok(format!("{INVITE}{}", B64.encode(ciphertext)))
}
fn unseal(key: &SecretKey, code: &str) -> Result<Ticket> {
    let data = key
        .unseal(&decode(code, INVITE)?)
        .map_err(|_| anyhow::anyhow!("Invitation is damaged or belongs to a different device"))?;
    let ticket: Ticket = serde_json::from_slice(&data)?;
    ticket.host.validate()?;
    Ok(ticket)
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Request {
    action: String,
    code: String,
    address: String,
    expected: String,
    light: bool,
    monitor: u32,
    fps: Option<u32>,
    encoder: String,
    clipboard: String,
    mute: bool,
    files: Vec<PathBuf>,
    folder: Option<PathBuf>,
}
fn event(name: &str, value: Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "LDUI {}", json!({"event":name,"value":value}))?;
    out.flush()?;
    Ok(())
}
pub async fn run(dir: &Path, id: &Identity) -> Result<()> {
    let mut line = String::new();
    std::io::stdin().lock().take(131073).read_line(&mut line)?;
    ensure!(line.len() <= 131072, "Request too large");
    let req: Request = serde_json::from_str(&line).context("Invalid desktop request")?;
    crate::session_ui::set_light(req.light);
    let key = store::invitation_key(dir)?;
    let device = Device {
        name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
        card: id.card().clone(),
        wrapping: *key.public_key().as_bytes(),
    };
    if req.action == "device" {
        let mut details = device.details()?;
        let displays: Vec<_> = crate::input::Monitor::available()
            .unwrap_or_default()
            .into_iter()
            .map(|(index, monitor)| {
                json!({
                    "index": index, "x": monitor.left, "y": monitor.top,
                    "width": monitor.width, "height": monitor.height
                })
            })
            .collect();
        details["displays"] = json!(displays);
        return event("device", details);
    }
    if req.action == "inspect" {
        let ticket = unseal(&key, &req.code)?;
        return event("peer", ticket.host.details()?);
    }
    let cancel = tokio::sync::oneshot::channel();
    // The GUI holds stdin open until Cancel or Exit. Closing its pipe also
    // releases the session if the desktop launcher terminates unexpectedly.
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_line(&mut String::new());
        let _ = cancel.0.send(());
    });
    let session = async {
        let workflows = DesktopWorkflows::new(FileOptions {
            send_file: req.files,
            receive_dir: req.folder,
        })?;
        match req.action.as_str() {
            "share" => {
                let peer = Device::parse(&req.code)?;
                let address: SocketAddr = req
                    .address
                    .trim()
                    .parse()
                    .context("Enter an IP address and UDP port (IPv6 in brackets)")?;
                let any: IpAddr = if address.is_ipv4() {
                    std::net::Ipv4Addr::UNSPECIFIED.into()
                } else {
                    std::net::Ipv6Addr::UNSPECIFIED.into()
                };
                let fps = req.fps.unwrap_or(60);
                ensure!(
                    (1..=120).contains(&fps),
                    "Frame rate must be between 1 and 120"
                );
                let encoder = match req.encoder.as_str() {
                    "" | "auto" => Encoder::Auto,
                    "nvenc" => Encoder::Nvenc,
                    "vp8" => Encoder::Vp8,
                    _ => bail!("Unknown video encoder"),
                };
                let monitor = remote::Capture {
                    monitor: req.monitor,
                    fps,
                    encoder,
                };
                let listener = Listener::bind_desktop(
                    id,
                    &peer.card,
                    SocketAddr::new(any, address.port()),
                    Some(address),
                )?;
                event(
                    "invite",
                    json!({"code":seal(&peer,&device,listener.invitation())?,"peer":peer.details()?}),
                )?;
                remote::host(listener, &peer.card.fingerprint()?, monitor, workflows).await
            }
            "join" => {
                let ticket = unseal(&key, &req.code)?;
                let fingerprint = ticket.host.card.fingerprint()?;
                ensure!(
                    req.expected.is_empty() || req.expected == fingerprint,
                    "Invitation belongs to a different PC than the selected recent PC"
                );
                let clipboard = match req.clipboard.as_str() {
                    "" | "off" => None,
                    "send" => Some(ClipboardMode::Send),
                    "receive" => Some(ClipboardMode::Receive),
                    "both" => Some(ClipboardMode::Both),
                    _ => bail!("Unknown clipboard setting"),
                };
                let session = view_with_workflows(
                    id,
                    &ticket.host.card,
                    &ticket.invite,
                    workflows.options(false, clipboard),
                )
                .await?;
                event("approved", ticket.host.details()?)?;
                remote::viewer(session, req.mute, workflows).await
            }
            _ => bail!("Unknown desktop action"),
        }
    };
    tokio::select! {result=session=>result,_=cancel.1=>Ok(())}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn invitation_only_opens_for_the_selected_device() -> Result<()> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        let key = SecretKey::generate(&mut OsRng);
        let peer = Device {
            name: "viewer".into(),
            card: viewer.card().clone(),
            wrapping: *key.public_key().as_bytes(),
        };
        let local = Device {
            name: "host".into(),
            card: host.card().clone(),
            wrapping: *SecretKey::generate(&mut OsRng).public_key().as_bytes(),
        };
        let listener = Listener::bind_desktop(&host, viewer.card(), "127.0.0.1:0".parse()?, None)?;
        let code = seal(
            &Device::parse(&peer.code()?)?,
            &local,
            listener.invitation(),
        )?;
        assert!(unseal(&SecretKey::generate(&mut OsRng), &code).is_err());
        assert_eq!(
            unseal(&key, &code)?.host.card.fingerprint()?,
            local.card.fingerprint()?
        );
        let mut data = decode(&code, INVITE)?;
        let i = data.len() - 1;
        data[i] ^= 1;
        assert!(unseal(&key, &format!("{INVITE}{}", B64.encode(data))).is_err());
        Ok(())
    }
}
