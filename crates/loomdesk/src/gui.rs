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
    routes: Vec<IpAddr>,
    map_port: bool,
}
impl Request {
    fn capture(&self) -> Result<remote::Capture> {
        let fps = self.fps.unwrap_or(60);
        ensure!(
            (1..=120).contains(&fps),
            "Frame rate must be between 1 and 120"
        );
        let encoder = match self.encoder.as_str() {
            "" | "auto" => Encoder::Auto,
            "nvenc" => Encoder::Nvenc,
            "vp8" => Encoder::Vp8,
            _ => bail!("Unknown video encoder"),
        };
        Ok(remote::Capture {
            monitor: self.monitor,
            fps,
            encoder,
        })
    }
    fn clipboard_mode(&self) -> Result<Option<ClipboardMode>> {
        Ok(match self.clipboard.as_str() {
            "" | "off" => None,
            "send" => Some(ClipboardMode::Send),
            "receive" => Some(ClipboardMode::Receive),
            "both" => Some(ClipboardMode::Both),
            _ => bail!("Unknown clipboard setting"),
        })
    }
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
    let (commands, mut controls) = tokio::sync::mpsc::channel::<String>(1);
    // The GUI holds stdin open until Cancel or Exit. Closing its pipe also
    // releases the session if the desktop launcher terminates unexpectedly.
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut stream = stdin.lock();
        loop {
            let mut line = String::new();
            match (&mut stream).take(2049).read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(len) if len > 2048 => break,
                Ok(_) => {
                    let _ = commands.try_send(line.trim().to_owned());
                }
            }
        }
        let _ = cancel.0.send(());
    });
    let mut mapping = None;
    let session = async {
        let workflows = DesktopWorkflows::new(FileOptions {
            send_file: req.files.clone(),
            receive_dir: req.folder.clone(),
        })?;
        match req.action.as_str() {
            "offer" | "dial" => {
                direct_session(
                    &req,
                    id,
                    &device,
                    &key,
                    workflows,
                    &mut mapping,
                    &mut controls,
                )
                .await
            }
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
                let monitor = req.capture()?;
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
                let clipboard = req.clipboard_mode()?;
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
    let result = tokio::select! {result=session=>result,_=cancel.1=>Ok(())};
    if let Some(mapper) = mapping {
        mapper.deactivate();
        // Let the gateway request finish before the worker's runtime exits.
        // A finite lease also expires if the gateway or process disappears.
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    }
    result
}

use loomdesk_core::direct::{self, Contact, Invite, Offer};
use std::time::Duration;
use tokio::{sync::mpsc, time::timeout};

async fn direct_session(
    req: &Request,
    id: &Identity,
    device: &Device,
    key: &SecretKey,
    workflows: DesktopWorkflows,
    mapping: &mut Option<portmapper::Client>,
    controls: &mut mpsc::Receiver<String>,
) -> Result<()> {
    let expected = (!req.expected.is_empty()).then_some(req.expected.as_str());
    let host = req.action == "offer";
    let name = &device.name;
    let contact = if req.action == "dial" {
        let ticket = if let Some(payload) = req.code.trim().strip_prefix("LDP2-") {
            ensure!(payload.len() <= 680, "Invitation is too long");
            let plain = key.unseal(&B64.decode(payload)?).map_err(|_| {
                anyhow::anyhow!("Private invitation belongs to a different device or was damaged")
            })?;
            Invite::parse(std::str::from_utf8(&plain)?)?
        } else {
            Invite::parse(&req.code)?
        };
        ensure!(
            !ticket.reverse,
            "This is a return invitation. Paste it on the sharing PC under Connect back."
        );
        let fingerprint = ticket.fingerprint();
        ensure!(
            expected.is_none_or(|p| p == fingerprint),
            "Invitation belongs to a different recent PC"
        );
        match direct::dial(id, &ticket, name).await {
            Ok(contact) => contact,
            Err(e) if e.is::<direct::NoRoute>() => {
                event(
                    "progress",
                    json!({"text":"The host could not be reached. Preparing a return invitation…"}),
                )?;
                wait_for_peer(req, id, name, Audience::Return(&ticket), mapping, controls).await?
            }
            Err(e) => return Err(e),
        }
    } else {
        let recipient = if req.code.is_empty() {
            None
        } else {
            Some(Device::parse(&req.code)?)
        };
        if let Some(peer) = &recipient {
            ensure!(
                expected == Some(peer.card.fingerprint()?.as_str()),
                "Recent device identity changed"
            );
        }
        wait_for_peer(
            req,
            id,
            name,
            Audience::Host {
                expected,
                recipient: recipient.as_ref(),
            },
            mapping,
            controls,
        )
        .await?
    };
    let fingerprint = contact.fingerprint()?;
    let wrapping = contact.exchange_wrapping_key(&device.wrapping).await?;
    let details = Device {
        name: contact.name.clone(),
        card: contact.peer_card(),
        wrapping,
    }
    .details()?;
    event("authenticated", details.clone())?;
    if host {
        remote::host_request(
            contact.host().await?,
            &fingerprint,
            req.capture()?,
            workflows,
        )
        .await
    } else {
        let session = contact
            .view(workflows.options(false, req.clipboard_mode()?))
            .await?;
        event("approved", details)?;
        remote::viewer(session, req.mute, workflows).await
    }
}

enum Audience<'a> {
    Host {
        expected: Option<&'a str>,
        recipient: Option<&'a Device>,
    },
    Return(&'a Invite),
}
async fn wait_for_peer(
    req: &Request,
    id: &Identity,
    name: &str,
    audience: Audience<'_>,
    mapping: &mut Option<portmapper::Client>,
    controls: &mut mpsc::Receiver<String>,
) -> Result<Contact> {
    let reverse = matches!(audience, Audience::Return(_));
    let return_pin = match audience {
        Audience::Return(ticket) => Some(ticket.fingerprint()),
        _ => None,
    };
    let expected = match audience {
        Audience::Host { expected, .. } => expected,
        Audience::Return(_) => return_pin.as_deref(),
    };
    let manual = if req.address.trim().is_empty() {
        None
    } else {
        Some(
            req.address
                .trim()
                .parse::<SocketAddr>()
                .context("Enter a numeric IP and port. Use brackets around IPv6.")?,
        )
    };
    let offer = match manual {
        Some(address) => Offer::bind(id, reverse, expected, address.port())?,
        None => Offer::bind(id, reverse, expected, 0)?,
    };
    let port = offer.port();
    let mut routes: Vec<_> = manual.into_iter().collect();
    if manual.is_none() {
        routes.extend(
            req.routes
                .iter()
                .filter(|ip| !ip.is_loopback())
                .map(|ip| SocketAddr::new(*ip, port)),
        );
        routes.sort_by_key(|a| match a.ip() {
            IpAddr::V6(v) if (v.octets()[0] & 0xe0) == 0x20 => 0,
            IpAddr::V4(v) if !v.is_private() => 1,
            _ => 2,
        });
    }
    // Discover only the local gateway. The mapper renews its lease for the
    // lifetime of the listener and any approved session.
    let mut changes = None;
    if manual.is_none()
        && req.map_port
        && offer.supports(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
        && req.routes.iter().any(IpAddr::is_ipv4)
    {
        let client = mapping.insert(portmapper::Client::default());
        let _ = timeout(Duration::from_secs(3), client.probe()).await;
        let mut watcher = client.watch_external_address();
        client
            .update_local_port(std::num::NonZeroU16::new(port).context("Invalid bound UDP port")?);
        let _ = timeout(Duration::from_secs(4), watcher.changed()).await;
        changes = Some(watcher);
    }
    let publish = |mapped: Option<std::net::SocketAddrV4>| -> Result<()> {
        let mut candidates = routes.clone();
        if let Some(a) = mapped {
            candidates.insert(0, SocketAddr::V4(a));
        }
        let t = offer.invitation(&candidates)?;
        let code = match audience {
            Audience::Return(original) => original.seal_return(&t)?,
            Audience::Host {
                recipient: Some(peer),
                ..
            } => {
                let ciphertext = PublicKey::from(peer.wrapping)
                    .seal(&mut OsRng, t.encode().as_bytes())
                    .map_err(|_| anyhow::anyhow!("Could not encrypt private invitation"))?;
                format!("LDP2-{}", B64.encode(ciphertext))
            }
            _ => t.encode(),
        };
        let routes = if manual.is_some() {
            "Manual address"
        } else if mapped.is_some() {
            "Router mapping available"
        } else if t
            .routes
            .iter()
            .any(|a| matches!(a.ip(), IpAddr::V6(v) if v.octets()[0]&0xe0==0x20))
        {
            "Global IPv6 available"
        } else {
            "Interface addresses · no router mapping reported"
        };
        event(
            "ready",
            json!({"code":code,"reverse":reverse,"routes":routes}),
        )
    };
    publish(changes.as_ref().and_then(|c| *c.borrow()))?;
    let updates = async {
        if let Some(w) = changes.as_mut() {
            while w.changed().await.is_ok() {
                publish(*w.borrow_and_update())?;
            }
        }
        std::future::pending::<Result<Contact>>().await
    };
    let back = async {
        while let Some(code) = controls.recv().await {
            let attempt = async {
                let ticket = offer.open_return(&code)?;
                ensure!(ticket.reverse, "Paste the viewer’s return invitation here.");
                ensure!(
                    expected.is_none_or(|p| p == ticket.fingerprint()),
                    "Return invitation belongs to a different recent PC"
                );
                direct::dial(id, &ticket, name).await
            }
            .await;
            match attempt {
                Ok(contact) => return Ok(contact),
                Err(e) => event(
                    "progress",
                    json!({"text":format!("{e}. Still waiting. If both directions fail, use a reachable address under Advanced.")}),
                )?,
            }
        }
        std::future::pending::<Result<Contact>>().await
    };
    tokio::select! {r=offer.accept(name)=>r,r=back,if !reverse=>r,r=updates=>r}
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
