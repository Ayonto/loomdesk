//! One-use invitations exchanged out of band. Network direction and desktop
//! ownership are independent, including during session resumption.
mod verify;
use super::{ATTEMPT, PendingDesktop, Session, VALID_FOR, Workflows, now, receive_grant};
use crate::{DEVICE_NAME, DeviceCard, Identity};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use quinn::{Connection, Endpoint};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};

const PREFIX: &str = "LD2-";
const MAX_ROUTES: usize = 12;
#[derive(Clone)]
pub struct Invite {
    pub reverse: bool,
    pin: [u8; 32],
    secret: [u8; 16],
    expiry: u64,
    pub routes: Vec<SocketAddr>,
}
fn usable(a: SocketAddr) -> bool {
    a.port() != 0
        && !a.ip().is_unspecified()
        && !a.ip().is_multicast()
        && !matches!(a.ip(),IpAddr::V4(v) if v.is_broadcast())
        && !matches!(a.ip(),IpAddr::V6(v) if v.is_unicast_link_local() || v.to_ipv4_mapped().is_some())
}
impl Invite {
    fn return_cipher(&self) -> crypto_secretbox::XSalsa20Poly1305 {
        use crypto_secretbox::aead::KeyInit;
        use sha2::{Digest, Sha256};
        let key = Sha256::new()
            .chain_update(b"LoomDesk/return-invitation/v2")
            .chain_update(self.secret)
            .finalize();
        crypto_secretbox::XSalsa20Poly1305::new(&key)
    }
    pub fn seal_return(&self, reply: &Invite) -> Result<String> {
        use crypto_secretbox::aead::{Aead, AeadCore, OsRng};
        ensure!(
            !self.reverse && reply.reverse,
            "Invalid return invitation roles"
        );
        let nonce = crypto_secretbox::XSalsa20Poly1305::generate_nonce(&mut OsRng);
        let mut data = nonce.to_vec();
        data.extend(
            self.return_cipher()
                .encrypt(&nonce, reply.encode().as_bytes())
                .map_err(|_| anyhow::anyhow!("Could not protect return invitation"))?,
        );
        Ok(format!("LDR2-{}", URL_SAFE_NO_PAD.encode(data)))
    }
    fn open_return(&self, code: &str) -> Result<Invite> {
        use crypto_secretbox::aead::Aead;
        let payload = code
            .strip_prefix("LDR2-")
            .context("Paste the return invitation starting with LDR2-")?;
        ensure!(payload.len() <= 640, "Return invitation is too long");
        let data = URL_SAFE_NO_PAD.decode(payload)?;
        ensure!(data.len() >= 40, "Incomplete return invitation");
        let (nonce, ciphertext) = data.split_at(24);
        let plain = self
            .return_cipher()
            .decrypt(nonce.into(), ciphertext)
            .map_err(|_| {
                anyhow::anyhow!("Return invitation does not match this sharing request")
            })?;
        let reply = Self::parse(std::str::from_utf8(&plain)?)?;
        ensure!(reply.reverse, "Invalid return invitation");
        Ok(reply)
    }
    pub fn fingerprint(&self) -> String {
        hex::encode(self.pin)
    }
    pub fn encode(&self) -> String {
        let mut b = vec![u8::from(self.reverse)];
        b.extend((self.expiry as u32).to_be_bytes());
        b.extend(self.pin);
        b.extend(self.secret);
        for a in &self.routes {
            match a.ip() {
                IpAddr::V4(ip) => {
                    b.push(4);
                    b.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    b.push(6);
                    b.extend(ip.octets());
                }
            }
            b.extend(a.port().to_be_bytes());
        }
        format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(b))
    }
    pub fn parse(code: &str) -> Result<Self> {
        let payload = code
            .trim()
            .strip_prefix(PREFIX)
            .context("Paste a LoomDesk invitation starting with LD2-")?;
        ensure!(payload.len() <= 400, "Invitation is too long");
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .context("Incomplete invitation")?;
        let mut r = bytes.as_slice();
        fn take<const N: usize>(r: &mut &[u8]) -> Result<[u8; N]> {
            let mut out = [0; N];
            r.read_exact(&mut out).context("Incomplete invitation")?;
            Ok(out)
        }
        let reverse = match take::<1>(&mut r)? {
            [0] => false,
            [1] => true,
            _ => bail!("Unknown invitation type"),
        };
        let expiry = u32::from_be_bytes(take(&mut r)?) as u64;
        let time = now()?;
        ensure!(
            expiry > time,
            "Invitation expired. Ask for a fresh invitation."
        );
        ensure!(
            expiry <= time + VALID_FOR.as_secs() + 60,
            "Invalid invitation expiry. Check both PC clocks."
        );
        let pin = take(&mut r)?;
        let secret = take(&mut r)?;
        let mut routes = vec![];
        while !r.is_empty() {
            ensure!(routes.len() < MAX_ROUTES, "Too many invitation addresses");
            let ip = match take::<1>(&mut r)? {
                [4] => IpAddr::V4(Ipv4Addr::from(take::<4>(&mut r)?)),
                [6] => IpAddr::V6(Ipv6Addr::from(take::<16>(&mut r)?)),
                _ => bail!("Invalid invitation address"),
            };
            let a = SocketAddr::new(ip, u16::from_be_bytes(take(&mut r)?));
            ensure!(
                usable(a) && !routes.contains(&a),
                "Invalid invitation route"
            );
            routes.push(a);
        }
        ensure!(!routes.is_empty(), "Invitation has no routes");
        Ok(Self {
            reverse,
            pin,
            secret,
            expiry,
            routes,
        })
    }
}
fn pin(s: &str) -> Result<[u8; 32]> {
    hex::decode(s)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid device fingerprint"))
}
fn endpoint(config: &quinn::ServerConfig, ip: IpAddr, port: u16) -> Result<Endpoint> {
    let s = Socket::new(
        if ip.is_ipv6() {
            Domain::IPV6
        } else {
            Domain::IPV4
        },
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    if ip.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.bind(&SocketAddr::new(ip, port).into())?;
    s.set_nonblocking(true)?;
    Ok(Endpoint::new(
        Default::default(),
        Some(config.clone()),
        s.into(),
        Arc::new(quinn::TokioRuntime),
    )?)
}
pub struct Offer {
    endpoints: Vec<Endpoint>,
    config: quinn::ServerConfig,
    token: Invite,
    deadline: Instant,
    listening: AtomicBool,
}
impl Offer {
    pub fn open_return(&self, code: &str) -> Result<Invite> {
        self.token.open_return(code)
    }
    pub fn bind(id: &Identity, reverse: bool, expected: Option<&str>, port: u16) -> Result<Self> {
        let config = verify::server(id, expected.map(pin).transpose()?)?;
        let mut endpoints = vec![];
        let mut bound = port;
        let mut last = None;
        for ip in [
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        ] {
            match endpoint(&config, ip, bound) {
                Ok(ep) => {
                    bound = ep.local_addr()?.port();
                    endpoints.push(ep);
                }
                Err(e) => last = Some(e),
            }
        }
        if endpoints.is_empty() {
            return Err(last.unwrap()).context("Could not open a UDP listener");
        }
        let mut secret = [0; 16];
        getrandom::fill(&mut secret).map_err(|e| anyhow::anyhow!("OS randomness: {e}"))?;
        let token = Invite {
            reverse,
            pin: pin(&id.card.fingerprint()?)?,
            secret,
            expiry: now()? + VALID_FOR.as_secs(),
            routes: vec![],
        };
        Ok(Self {
            endpoints,
            config,
            token,
            deadline: Instant::now() + VALID_FOR,
            listening: AtomicBool::new(false),
        })
    }
    pub fn port(&self) -> u16 {
        self.endpoints[0]
            .local_addr()
            .expect("bound endpoint")
            .port()
    }
    pub fn supports(&self, ip: IpAddr) -> bool {
        self.endpoints
            .iter()
            .any(|ep| ep.local_addr().is_ok_and(|a| a.is_ipv4() == ip.is_ipv4()))
    }
    pub fn invitation(&self, routes: &[SocketAddr]) -> Result<Invite> {
        let mut t = self.token.clone();
        for a in routes
            .iter()
            .copied()
            .filter(|a| usable(*a) && self.supports(a.ip()))
        {
            if t.routes.len() < MAX_ROUTES && !t.routes.contains(&a) {
                t.routes.push(a);
            }
        }
        ensure!(
            !t.routes.is_empty(),
            "No usable address. Connect to a network or enter an address under Advanced."
        );
        Ok(t)
    }
    pub async fn accept(&self, name: &str) -> Result<Contact> {
        validate_name(name)?;
        ensure!(
            !self.listening.swap(true, Ordering::Relaxed),
            "Invitation already used"
        );
        let mut attempts = JoinSet::new();
        let secret = self.token.secret;
        let accepting = async {
            loop {
                tokio::select! {
                    result = attempts.join_next(), if !attempts.is_empty() => {
                        if let Some(Ok(Ok((ep, connection, peer, peer_name)))) = result {
                            for e in &self.endpoints { e.set_server_config(None); }
                            let session = Session {
                                endpoint: ep, connection, peer, server: Some(self.config.clone()),
                                grant: None, host: !self.token.reverse,
                            };
                            return Ok(Contact { session, name: peer_name });
                        }
                    }
                    candidate = next_incoming(&self.endpoints) => {
                        let (endpoint, incoming) = candidate?;
                        if attempts.len() >= 12 { incoming.refuse(); continue; }
                        let local = name.to_owned();
                        attempts.spawn(async move {
                            let (connection, peer, name) = timeout(ATTEMPT, introduction(incoming, secret, local)).await??;
                            Ok::<_, anyhow::Error>((endpoint, connection, peer, name))
                        });
                    }
                }
            }
        };
        timeout_at(self.deadline, accepting)
            .await
            .context("Invitation expired. Create a fresh invitation.")?
    }
}
async fn introduction(
    incoming: quinn::Incoming,
    secret: [u8; 16],
    local: String,
) -> Result<(Connection, DeviceCard, String)> {
    let conn = incoming.await?;
    let peer = peer_card(&conn)?;
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let hello: Hello = serde_json::from_slice(&rx.read_to_end(512).await?)?;
    ensure!(hello.secret == secret, "Invalid invitation proof");
    validate_name(&hello.name)?;
    tx.write_all(local.as_bytes()).await?;
    tx.finish()?;
    Ok((conn, peer, hello.name))
}
async fn next_incoming(e: &[Endpoint]) -> Result<(Endpoint, quinn::Incoming)> {
    let get = |i: usize| async move {
        let ep = &e[i];
        Ok((ep.clone(), ep.accept().await.context("Listener closed")?))
    };
    if e.len() == 1 {
        return get(0).await;
    }
    tokio::select! {r=get(0)=>r,r=get(1)=>r}
}
#[derive(Serialize, Deserialize)]
struct Hello {
    secret: [u8; 16],
    name: String,
}
fn validate_name(s: &str) -> Result<()> {
    ensure!(
        !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control),
        "Invalid device name"
    );
    Ok(())
}
fn peer_card(conn: &Connection) -> Result<DeviceCard> {
    let chain = conn
        .peer_identity()
        .and_then(|id| {
            id.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
                .ok()
        })
        .context("Missing device identity")?;
    Ok(DeviceCard {
        certificate: hex::encode(chain.first().context("Missing device certificate")?),
    })
}
pub struct Contact {
    session: Session,
    pub name: String,
}
impl Contact {
    pub fn peer_card(&self) -> DeviceCard {
        self.session.peer.clone()
    }
    pub async fn exchange_wrapping_key(&self, local: &[u8; 32]) -> Result<[u8; 32]> {
        timeout(ATTEMPT, async {
            let (mut send, mut recv) = if self.session.host {
                self.session.connection.accept_bi().await?
            } else {
                self.session.connection.open_bi().await?
            };
            send.write_all(local).await?;
            send.finish()?;
            let bytes = recv.read_to_end(32).await?;
            bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("Invalid device encryption key"))
        })
        .await
        .context("Device key exchange timed out")?
    }
    pub fn fingerprint(&self) -> Result<String> {
        self.session.peer.fingerprint()
    }
    pub async fn host(self) -> Result<PendingDesktop> {
        ensure!(self.session.host, "This invitation is for viewing");
        let (reply, mut rx) = timeout(ATTEMPT, self.session.connection.accept_bi()).await??;
        let requested = serde_json::from_slice(&timeout(ATTEMPT, rx.read_to_end(512)).await??)?;
        Ok(PendingDesktop {
            session: self.session,
            requested,
            reply,
        })
    }
    pub async fn view(mut self, requested: Workflows) -> Result<Session> {
        ensure!(!self.session.host, "This invitation is for sharing");
        let (mut tx, mut reply) = self.session.connection.open_bi().await?;
        tx.write_all(&serde_json::to_vec(&requested)?).await?;
        tx.finish()?;
        receive_grant(&mut self.session, &mut reply, requested).await?;
        Ok(self.session)
    }
}
#[derive(Debug)]
pub struct NoRoute;
impl std::fmt::Display for NoRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No direct route reached the invited PC")
    }
}
impl std::error::Error for NoRoute {}

pub async fn dial(id: &Identity, t: &Invite, name: &str) -> Result<Contact> {
    validate_name(name)?;
    ensure!(now()? < t.expiry, "Invitation expired");
    let cfg = verify::client(id, t.pin)?;
    let mut attempts = JoinSet::new();
    for (i, route) in t.routes.iter().copied().enumerate() {
        let cfg = cfg.clone();
        attempts.spawn(async move {
            tokio::time::sleep(Duration::from_millis(140 * i as u64)).await;
            let ip = if route.is_ipv6() {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            } else {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            };
            let mut ep = Endpoint::client(SocketAddr::new(ip, 0))?;
            ep.set_default_client_config(cfg);
            let conn = ep.connect(route, DEVICE_NAME)?.await?;
            Ok::<_, anyhow::Error>((ep, conn))
        });
    }
    let (ep, conn) = timeout(ATTEMPT, async {
        while let Some(item) = attempts.join_next().await {
            if let Ok(Ok(pair)) = item {
                return Ok(pair);
            }
        }
        Err(NoRoute)
    })
    .await
    .map_err(|_| NoRoute)??;
    drop(attempts);
    let peer = peer_card(&conn)?;
    let hello = Hello {
        secret: t.secret,
        name: name.to_owned(),
    };
    let remote = timeout(ATTEMPT, async {
        let (mut tx, mut rx) = conn.open_bi().await?;
        tx.write_all(&serde_json::to_vec(&hello)?).await?;
        tx.finish()?;
        let name = String::from_utf8(rx.read_to_end(128).await?)?;
        validate_name(&name)?;
        Ok::<_, anyhow::Error>(name)
    })
    .await
    .context("Invitation handshake timed out")??;
    Ok(Contact {
        session: Session {
            endpoint: ep,
            connection: conn,
            peer,
            server: None,
            grant: None,
            host: t.reverse,
        },
        name: remote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowChannel;
    #[tokio::test]
    async fn return_invitation_is_bound_to_the_original_offer() -> Result<()> {
        let id = Identity::generate()?;
        let host = Offer::bind(&id, false, None, 0)?;
        let other = Offer::bind(&id, false, None, 0)?;
        let viewer = Offer::bind(&Identity::generate()?, true, None, 0)?;
        let make =
            |o: &Offer| o.invitation(&[SocketAddr::new(Ipv4Addr::LOCALHOST.into(), o.port())]);
        let reply = make(&host)?.seal_return(&make(&viewer)?)?;
        assert_eq!(host.open_return(&reply)?.routes, make(&viewer)?.routes);
        assert!(other.open_return(&reply).is_err());
        assert!(host.open_return(&make(&viewer)?.encode()).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn external_udp_port_can_differ_from_listener_port() -> Result<()> {
        let id = Identity::generate()?;
        let caller = Identity::generate()?;
        let offer = Offer::bind(&id, false, None, 0)?;
        let internal = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), offer.port());
        // A local two-way UDP forward represents a gateway-assigned external port.
        let gateway = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let advertised = gateway.local_addr()?;
        assert_ne!(advertised.port(), offer.port());
        let task = tokio::spawn(async move {
            let mut packet = [0; 2048];
            let mut viewer = None;
            while let Ok((n, source)) = gateway.recv_from(&mut packet).await {
                let target = if source == internal {
                    let Some(v) = viewer else { continue };
                    v
                } else {
                    viewer = Some(source);
                    internal
                };
                gateway.send_to(&packet[..n], target).await?;
            }
            Ok::<(), std::io::Error>(())
        });
        let bad = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1);
        let invite = offer.invitation(&[bad, advertised])?;
        let (host, viewer) =
            tokio::try_join!(offer.accept("Host"), dial(&caller, &invite, "Viewer"))?;
        assert_eq!(viewer.session.connection.remote_address(), advertised);
        assert_eq!(host.fingerprint()?, caller.card.fingerprint()?);
        task.abort();
        Ok(())
    }

    #[tokio::test]
    async fn one_invitation_in_both_network_directions() -> Result<()> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        for (reverse, ip) in [
            (false, IpAddr::V4(Ipv4Addr::LOCALHOST)),
            (true, IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ] {
            let (listener, caller) = if reverse {
                (&viewer, &host)
            } else {
                (&host, &viewer)
            };
            let offer = Offer::bind(listener, reverse, Some(&caller.card.fingerprint()?), 0)?;
            let ticket = offer.invitation(&[SocketAddr::new(ip, offer.port())])?;
            let compact = ticket.encode();
            assert!(compact.len() < 110);
            let ticket = Invite::parse(&compact)?;
            let (inbound, outbound) =
                tokio::try_join!(offer.accept("Listener"), dial(caller, &ticket, "Caller"))?;
            let (h, v) = if reverse {
                (outbound, inbound)
            } else {
                (inbound, outbound)
            };
            assert_eq!(h.fingerprint()?, viewer.card.fingerprint()?);
            assert_eq!(v.fingerprint()?, host.card.fingerprint()?);
            let rights = Workflows {
                files_to_host: true,
                ..Default::default()
            };
            let (h, v) = tokio::try_join!(
                async { h.host().await?.approve_workflows(false, rights).await },
                v.view(rights)
            )?;
            tokio::try_join!(
                h.workflow_channel(WorkflowChannel::FilesToHost),
                v.workflow_channel(WorkflowChannel::FilesToHost)
            )?;
        }
        Ok(())
    }
    #[tokio::test]
    async fn invalid_requests_leave_invitation_available() -> Result<()> {
        let owner = Identity::generate()?;
        let guest = Identity::generate()?;
        let other = Identity::generate()?;
        let offer = Offer::bind(&owner, false, Some(&guest.card.fingerprint()?), 0)?;
        let ticket =
            offer.invitation(&[SocketAddr::new(Ipv4Addr::LOCALHOST.into(), offer.port())])?;
        let attempts = async {
            let mut altered = ticket.clone();
            altered.secret[0] ^= 1;
            assert!(dial(&guest, &altered, "Wrong secret").await.is_err());
            altered = ticket.clone();
            altered.pin[0] ^= 1;
            assert!(dial(&guest, &altered, "Wrong pin").await.is_err());
            assert!(dial(&other, &ticket, "Wrong device").await.is_err());
            let contact = dial(&guest, &ticket, "Correct").await?;
            assert!(contact.view(Default::default()).await.is_err());
            Ok::<(), anyhow::Error>(())
        };
        let decline = async {
            offer.accept("Owner").await?.host().await?.deny().await;
            Ok(())
        };
        tokio::try_join!(attempts, decline)?;
        assert!(offer.accept("Owner").await.is_err());
        let mut expired = ticket.clone();
        expired.expiry = now()? - 1;
        assert!(Invite::parse(&expired.encode()).is_err());
        assert!(Invite::parse(&format!("{}Z", ticket.encode())).is_err());
        Ok(())
    }
}
