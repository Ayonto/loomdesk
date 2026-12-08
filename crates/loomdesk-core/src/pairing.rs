use super::{DEVICE_NAME, DeviceCard, Identity};
use anyhow::{Context, Result, ensure};
use quinn::{
    Connection, Endpoint,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
use rustls::{RootCertStore, pki_types::CertificateDer, server::WebPkiClientVerifier};
use serde::{Deserialize, Serialize};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{Instant, timeout, timeout_at};
pub mod direct;

const ALPN: &[u8] = b"loomdesk/pair/1";
const DESKTOP: &[u8] = b"loomdesk/desktop/3";
pub const RESUME_WINDOW: Duration = Duration::from_secs(20);
const RECEIPT: &[u8] = b"loomdesk/pair/1 accepted";
const VALID_FOR: Duration = Duration::from_secs(300);
const ATTEMPT: Duration = Duration::from_secs(10);
const MAX_MESSAGE: usize = 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    version: u8,
    address: SocketAddr,
    listener_fingerprint: String,
    dialer_fingerprint: String,
    expires_unix: u64,
    nonce: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    desktop: bool,
}

impl Invitation {
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    nonce: String,
    message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflows: Option<Workflows>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflows {
    pub clipboard_to_host: bool,
    pub clipboard_to_viewer: bool,
    pub files_to_host: bool,
    pub files_to_viewer: bool,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum WorkflowChannel {
    Clipboard = 1,
    FilesToHost = 2,
    FilesToViewer = 3,
}
impl WorkflowChannel {
    pub fn enabled(self, rights: Workflows) -> bool {
        match self {
            Self::Clipboard => rights.clipboard_to_host || rights.clipboard_to_viewer,
            Self::FilesToHost => rights.files_to_host,
            Self::FilesToViewer => rights.files_to_viewer,
        }
    }
}

impl Workflows {
    pub fn intersection(self, other: Self) -> Self {
        Self {
            clipboard_to_host: self.clipboard_to_host && other.clipboard_to_host,
            clipboard_to_viewer: self.clipboard_to_viewer && other.clipboard_to_viewer,
            files_to_host: self.files_to_host && other.files_to_host,
            files_to_viewer: self.files_to_viewer && other.files_to_viewer,
        }
    }
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn trust(card: &DeviceCard) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    roots
        .add(card.certificate()?)
        .context("invalid trusted device certificate")?;
    Ok(roots)
}

// The TLS stack verifies signatures and proof of possession. Additionally require
// the exact enrolled leaf even if a supplied trust anchor can sign other leaves.
fn check_leaf(conn: &Connection, card: &DeviceCard) -> Result<()> {
    let chain = conn
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .context("missing peer certificate")?;
    ensure!(
        chain.first() == Some(&card.certificate()?),
        "peer certificate does not match its card"
    );
    Ok(())
}

fn transport(desktop: bool) -> Arc<quinn::TransportConfig> {
    let mut cfg = quinn::TransportConfig::default();
    cfg.max_concurrent_bidi_streams((if desktop { 4u32 } else { 1 }).into());
    cfg.max_concurrent_uni_streams((if desktop { 2u32 } else { 0 }).into());
    if desktop {
        cfg.keep_alive_interval(Some(Duration::from_millis(500)));
        cfg.max_idle_timeout(Some(Duration::from_secs(3).try_into().unwrap()));
        cfg.send_window(192 * 1024);
        cfg.datagram_receive_buffer_size(Some(12 * 1024));
        cfg.datagram_send_buffer_size(4096);
    }
    Arc::new(cfg)
}

pub struct Listener {
    endpoint: Endpoint,
    peer: DeviceCard,
    invitation: Invitation,
    deadline: Instant,
    resume_config: Option<quinn::ServerConfig>,
}

impl Listener {
    /// Bind immediately. With no advertised address the bound address must be
    /// concrete. Explicit NAT mappings may use a different external port.
    pub fn bind(
        id: &Identity,
        peer: &DeviceCard,
        bind: SocketAddr,
        advertised: Option<SocketAddr>,
    ) -> Result<Self> {
        Self::bind_for(id, peer, bind, advertised, false)
    }

    pub fn bind_desktop(
        id: &Identity,
        peer: &DeviceCard,
        bind: SocketAddr,
        advertised: Option<SocketAddr>,
    ) -> Result<Self> {
        Self::bind_for(id, peer, bind, advertised, true)
    }

    fn bind_for(
        id: &Identity,
        peer: &DeviceCard,
        bind: SocketAddr,
        advertised: Option<SocketAddr>,
        desktop: bool,
    ) -> Result<Self> {
        let verifier = WebPkiClientVerifier::builder(Arc::new(trust(peer)?)).build()?;
        let mut tls =
            rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
                .with_client_cert_verifier(verifier)
                .with_single_cert(vec![id.card.certificate()?], id.key().into())?;
        tls.alpn_protocols = vec![if desktop { DESKTOP } else { ALPN }.to_vec()];
        tls.max_early_data_size = 0;
        let mut server =
            quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
        server.transport_config(transport(desktop));
        let resume_config = desktop.then(|| server.clone());
        let endpoint = Endpoint::server(server, bind).context("cannot bind direct UDP listener")?;
        let address = advertised.unwrap_or(endpoint.local_addr()?);
        ensure!(
            !address.ip().is_unspecified() && address.port() != 0,
            "supply --advertise with the reachable numeric IP and UDP port"
        );
        let mut nonce = [0; 32];
        getrandom::fill(&mut nonce).map_err(|e| anyhow::anyhow!("OS random source: {e}"))?;
        let invitation = Invitation {
            version: 1,
            address,
            listener_fingerprint: id.card.fingerprint()?,
            dialer_fingerprint: peer.fingerprint()?,
            expires_unix: now()? + VALID_FOR.as_secs(),
            nonce: hex::encode(nonce),
            desktop,
        };
        Ok(Self {
            endpoint,
            peer: peer.clone(),
            invitation,
            deadline: Instant::now() + VALID_FOR,
            resume_config,
        })
    }

    pub fn invitation(&self) -> &Invitation {
        &self.invitation
    }

    /// Consume this listener after the first valid, acknowledged request.
    pub async fn receive(self) -> Result<String> {
        ensure!(!self.invitation.desktop, "expected a pairing listener");
        let (message, _session, mut send) = self.accept_request().await?;
        timeout(ATTEMPT, send.write_all(RECEIPT)).await??;
        send.finish()?;
        let _ = timeout(Duration::from_secs(2), send.stopped()).await;
        Ok(message.message)
    }

    pub async fn desktop_request(self) -> Result<PendingDesktop> {
        ensure!(self.invitation.desktop, "expected a desktop listener");
        let (request, session, reply) = self.accept_request().await?;
        Ok(PendingDesktop {
            session,
            reply,
            requested: request.workflows.unwrap_or_default(),
        })
    }

    async fn accept_request(self) -> Result<(Request, Session, quinn::SendStream)> {
        timeout_at(self.deadline, async {
            loop {
                let incoming = self.endpoint.accept().await.context("listener closed")?;
                let result = timeout(ATTEMPT, async {
                    let conn = incoming.await.context("mutual TLS handshake failed")?;
                    check_leaf(&conn, &self.peer)?;
                    let (send, mut recv) = conn.accept_bi().await?;
                    let bytes = recv.read_to_end(8192).await?;
                    let request: Request = serde_json::from_slice(&bytes)?;
                    ensure!(
                        request.nonce == self.invitation.nonce,
                        "invalid invitation proof"
                    );
                    ensure!(request.message.len() <= MAX_MESSAGE, "oversized message");
                    Ok::<_, anyhow::Error>((request, conn, send))
                })
                .await;
                match result {
                    Ok(Ok((message, conn, send))) => {
                        self.endpoint.set_server_config(None);
                        return Ok((
                            message,
                            Session {
                                connection: conn,
                                endpoint: self.endpoint,
                                peer: self.peer,
                                server: self.resume_config,
                                grant: None,
                                host: true,
                            },
                            send,
                        ));
                    }
                    Ok(Err(_)) => eprintln!("Pair attempt rejected."),
                    Err(_) => eprintln!("Pair attempt timed out."),
                }
            }
        })
        .await
        .context("invitation expired")?
    }
}

pub async fn connect(
    id: &Identity,
    peer: &DeviceCard,
    invite: &Invitation,
    message: &str,
) -> Result<()> {
    let (session, mut recv) = dial(id, peer, invite, message, None).await?;
    ensure!(
        timeout(ATTEMPT, recv.read_to_end(128)).await?? == RECEIPT,
        "invalid pairing receipt"
    );
    session.connection.close(0u32.into(), b"paired");
    session.endpoint.wait_idle().await;
    Ok(())
}

/// Keeps the UDP endpoint alive for the lifetime of the authenticated connection.
pub struct Session {
    pub connection: Connection,
    endpoint: Endpoint,
    peer: DeviceCard,
    server: Option<quinn::ServerConfig>,
    grant: Option<Grant>,
    host: bool,
}

// Only ever serialized inside the mutually authenticated connection. Neither the
// device card nor the invitation is a continuation credential.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    ticket: String,
    audio: bool,
    workflows: Workflows,
}

impl Session {
    pub fn workflows(&self) -> Workflows {
        self.grant.as_ref().map(|g| g.workflows).unwrap_or_default()
    }

    /// Viewer-initiated lanes are bound to the grant issued after local approval.
    /// Both endpoints open the negotiated lanes sequentially in protocol order.
    pub async fn workflow_channel(
        &self,
        lane: WorkflowChannel,
    ) -> Result<(quinn::SendStream, quinn::RecvStream)> {
        let grant = self.grant.as_ref().context("missing approval")?;
        ensure!(lane.enabled(grant.workflows), "workflow was not approved");
        let proof = [grant.ticket.as_bytes(), &[lane as u8]].concat();
        if self.host {
            let (send, mut recv) = self.connection.accept_bi().await?;
            let mut header = [0; 65];
            recv.read_exact(&mut header).await?;
            ensure!(header.as_slice() == proof, "invalid workflow authorization");
            Ok((send, recv))
        } else {
            let (mut send, recv) = self.connection.open_bi().await?;
            send.write_all(&proof).await?;
            Ok((send, recv))
        }
    }
    pub fn audio(&self) -> bool {
        self.grant.as_ref().is_some_and(|grant| grant.audio)
    }

    pub fn interrupted(&self) -> bool {
        matches!(
            self.connection.close_reason(),
            Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset)
        )
    }

    pub fn ended_by_peer(&self) -> bool {
        matches!(
            self.connection.close_reason(),
            Some(quinn::ConnectionError::ApplicationClosed(close)) if close.error_code == 0u32.into()
        )
    }

    pub async fn reconnect(&mut self) -> Result<()> {
        ensure!(
            self.interrupted(),
            "only a transport interruption can resume"
        );
        let grant = self.grant.take().context("session has no host approval")?;
        self.connection = self.resume_transport(&grant).await?;
        self.grant = Some(grant);
        Ok(())
    }

    async fn resume_transport(&self, grant: &Grant) -> Result<Connection> {
        let address = self.connection.remote_address();
        let endpoint = &self.endpoint;
        let peer = &self.peer;
        timeout(RESUME_WINDOW, async {
            if let Some(server) = &self.server {
                // Disable further handshakes on success, expiry or cancellation.
                struct Listening<'a>(&'a Endpoint);
                impl Drop for Listening<'_> {
                    fn drop(&mut self) {
                        self.0.set_server_config(None);
                    }
                }
                let _listening = Listening(endpoint);
                endpoint.set_server_config(Some(server.clone()));
                loop {
                    let incoming = endpoint.accept().await.context("resume listener closed")?;
                    let attempt = async {
                        let conn = incoming.await?;
                        check_leaf(&conn, peer)?;
                        let (mut send, mut recv) = conn.accept_bi().await?;
                        let proof = recv.read_to_end(64).await?;
                        ensure!(
                            proof == grant.ticket.as_bytes(),
                            "invalid session continuation"
                        );
                        send.write_all(b"resumed").await?;
                        send.finish()?;
                        Ok::<_, anyhow::Error>(conn)
                    };
                    if let Ok(Ok(conn)) = timeout(Duration::from_secs(2), attempt).await {
                        return Ok::<_, anyhow::Error>(conn);
                    }
                }
            } else {
                let mut delay = Duration::from_millis(150);
                loop {
                    let attempt = async {
                        let conn = endpoint.connect(address, DEVICE_NAME)?.await?;
                        check_leaf(&conn, peer)?;
                        let (mut send, mut recv) = conn.open_bi().await?;
                        send.write_all(grant.ticket.as_bytes()).await?;
                        send.finish()?;
                        ensure!(
                            recv.read_to_end(16).await? == b"resumed",
                            "host did not resume"
                        );
                        Ok::<_, anyhow::Error>(conn)
                    };
                    if let Ok(Ok(conn)) = timeout(Duration::from_secs(2), attempt).await {
                        return Ok(conn);
                    }
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(1));
                }
            }
        })
        .await
        .context("reconnect window expired; create a new invitation")?
    }
    pub async fn shutdown(self) {
        self.connection.close(0u32.into(), b"session ended");
        let _ = timeout(Duration::from_secs(1), self.endpoint.wait_idle()).await;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.connection.close(0u32.into(), b"session ended");
    }
}

/// The application can open media and input streams only after approving the request.
pub struct PendingDesktop {
    session: Session,
    reply: quinn::SendStream,
    pub requested: Workflows,
}

impl PendingDesktop {
    pub async fn disconnected(&self) {
        self.session.connection.closed().await;
    }
    pub async fn deny(self) {
        self.session
            .connection
            .close(1u32.into(), b"host declined the request");
        let _ = timeout(Duration::from_secs(1), self.session.endpoint.wait_idle()).await;
    }
    pub async fn approve(self, audio: bool) -> Result<Session> {
        self.approve_workflows(audio, Workflows::default()).await
    }

    pub async fn approve_workflows(mut self, audio: bool, allowed: Workflows) -> Result<Session> {
        let mut ticket = [0u8; 32];
        getrandom::fill(&mut ticket).map_err(|e| anyhow::anyhow!("OS randomness: {e}"))?;
        let grant = Grant {
            ticket: hex::encode(ticket),
            audio,
            workflows: allowed.intersection(self.requested),
        };
        timeout(ATTEMPT, self.reply.write_all(&serde_json::to_vec(&grant)?)).await??;
        self.reply.finish()?;
        self.session.grant = Some(grant);
        Ok(self.session)
    }
}

pub async fn view_desktop(
    id: &Identity,
    peer: &DeviceCard,
    invite: &Invitation,
) -> Result<Session> {
    view_with_workflows(id, peer, invite, Workflows::default()).await
}

pub async fn view_with_workflows(
    id: &Identity,
    peer: &DeviceCard,
    invite: &Invitation,
    requested: Workflows,
) -> Result<Session> {
    let (mut session, mut reply) = dial(id, peer, invite, "", Some(requested)).await?;
    receive_grant(&mut session, &mut reply, requested).await?;
    Ok(session)
}

async fn receive_grant(
    session: &mut Session,
    reply: &mut quinn::RecvStream,
    requested: Workflows,
) -> Result<()> {
    let answer = timeout(Duration::from_secs(75), reply.read_to_end(512))
        .await
        .context("host approval timed out")??;
    let grant: Grant = serde_json::from_slice(&answer).context("invalid host approval")?;
    ensure!(
        grant.workflows.intersection(requested) == grant.workflows,
        "host granted unrequested workflows"
    );
    ensure!(
        grant.ticket.len() == 64 && hex::decode(&grant.ticket).is_ok(),
        "invalid continuation credential"
    );
    session.grant = Some(grant);
    Ok(())
}

async fn dial(
    id: &Identity,
    peer: &DeviceCard,
    invite: &Invitation,
    message: &str,
    workflows: Option<Workflows>,
) -> Result<(Session, quinn::RecvStream)> {
    let desktop = workflows.is_some();
    ensure!(
        invite.desktop == desktop,
        "invitation is for a different mode"
    );
    ensure!(invite.version == 1, "unsupported invitation version");
    ensure!(now()? < invite.expires_unix, "invitation expired");
    ensure!(
        invite.listener_fingerprint == peer.fingerprint()?
            && invite.dialer_fingerprint == id.card.fingerprint()?,
        "device card does not match invitation"
    );
    ensure!(
        message.len() <= MAX_MESSAGE,
        "message limit is {MAX_MESSAGE} UTF-8 bytes"
    );
    ensure!(
        invite.nonce.len() == 64 && hex::decode(&invite.nonce).is_ok(),
        "invalid invitation nonce"
    );
    let mut tls = rustls::ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_root_certificates(trust(peer)?)
        .with_client_auth_cert(vec![id.card.certificate()?], id.key().into())?;
    tls.alpn_protocols = vec![if desktop { DESKTOP } else { ALPN }.to_vec()];
    tls.enable_early_data = false;
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport(desktop));
    let bind: IpAddr = if invite.address.is_ipv4() {
        std::net::Ipv4Addr::UNSPECIFIED.into()
    } else {
        std::net::Ipv6Addr::UNSPECIFIED.into()
    };
    let mut endpoint = Endpoint::client(SocketAddr::new(bind, 0))?;
    endpoint.set_default_client_config(cfg);
    timeout(ATTEMPT, async {
        let conn = endpoint
            .connect(invite.address, DEVICE_NAME)?
            .await
            .context("direct mutual TLS handshake failed")?;
        check_leaf(&conn, peer)?;
        let (mut send, recv) = conn.open_bi().await?;
        let request = Request {
            nonce: invite.nonce.clone(),
            message: message.to_owned(),
            workflows,
        };
        send.write_all(&serde_json::to_vec(&request)?).await?;
        send.finish()?;
        Ok((
            Session {
                connection: conn,
                endpoint,
                peer: peer.clone(),
                server: None,
                host: false,
                grant: None,
            },
            recv,
        ))
    })
    .await
    .context("peer timed out; verify its numeric address, UDP mapping and firewall")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resume_requires_the_approved_sessions_secret() -> Result<()> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        let listener = Listener::bind_desktop(&host, viewer.card(), "127.0.0.1:0".parse()?, None)?;
        let invite = listener.invitation().clone();
        let (mut sharing, mut viewing) = tokio::try_join!(
            async { listener.desktop_request().await?.approve(false).await },
            view_desktop(&viewer, host.card(), &invite)
        )?;
        assert!(sharing.reconnect().await.is_err());
        assert!(!viewing.audio());
        let host_grant = sharing.grant.as_ref().unwrap();
        let viewer_grant = viewing.grant.as_ref().unwrap();
        let accepting = sharing.resume_transport(host_grant);
        let attempts = async {
            // The original invitation and a new process with the paired device key
            // both lack the previous process's in-memory continuation credential.
            assert!(view_desktop(&viewer, host.card(), &invite).await.is_err());
            let wrong = viewing
                .endpoint
                .connect(invite.address(), DEVICE_NAME)?
                .await?;
            let (mut send, mut recv) = wrong.open_bi().await?;
            send.write_all(&[b'0'; 64]).await?;
            send.finish()?;
            assert!(recv.read_to_end(16).await.is_err());
            viewing.resume_transport(viewer_grant).await
        };
        let (accepted, resumed) = timeout(Duration::from_secs(5), async {
            tokio::try_join!(accepting, attempts)
        })
        .await??;
        check_leaf(&accepted, viewer.card())?;
        check_leaf(&resumed, host.card())?;
        assert!(!sharing.audio());
        viewing.connection.close(0u32.into(), b"explicit stop");
        assert!(viewing.reconnect().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn desktop_requires_a_fresh_host_decision() -> Result<()> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        for allow in [false, true] {
            let listener =
                Listener::bind_desktop(&host, viewer.card(), "127.0.0.1:0".parse()?, None)?;
            let invite = listener.invitation().clone();
            assert!(
                connect(&viewer, host.card(), &invite, "pair")
                    .await
                    .is_err()
            );
            let dial = view_desktop(&viewer, host.card(), &invite);
            tokio::pin!(dial);
            let pending = tokio::select! {
                p=listener.desktop_request()=>p?,
                _=&mut dial=>anyhow::bail!("viewer completed before the host decided"),
            };
            assert!(timeout(Duration::from_millis(40), &mut dial).await.is_err());
            if allow {
                let a = pending.approve(true).await?;
                let b = dial.await?;
                let mut video = a.connection.open_uni().await?;
                video.write_all(b"authenticated video").await?;
                video.finish()?;
                assert_eq!(
                    b.connection.accept_uni().await?.read_to_end(64).await?,
                    b"authenticated video"
                );
            } else {
                pending.deny().await;
                ensure!(
                    timeout(Duration::from_secs(2), dial).await?.is_err(),
                    "declined viewer was granted access"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn rejects_unknown_key_and_bad_nonce_then_pairs_in_both_directions() -> Result<()> {
        let a = Identity::generate()?;
        let b = Identity::generate()?;
        let stranger = Identity::generate()?;
        for (listener, dialer) in [(&a, &b), (&b, &a)] {
            let host = Listener::bind(listener, dialer.card(), "127.0.0.1:0".parse()?, None)?;
            let invite = host.invitation().clone();
            let task = tokio::spawn(host.receive());
            let mut expired = invite.clone();
            expired.expires_unix = now()?.saturating_sub(1);
            assert_eq!(
                connect(dialer, listener.card(), &expired, "expired")
                    .await
                    .unwrap_err()
                    .to_string(),
                "invitation expired"
            );
            let mut wrong_listener = invite.clone();
            wrong_listener.listener_fingerprint = stranger.card.fingerprint()?;
            assert!(
                connect(dialer, stranger.card(), &wrong_listener, "wrong listener")
                    .await
                    .is_err()
            );
            let mut tampered = invite.clone();
            tampered.dialer_fingerprint = stranger.card.fingerprint()?;
            assert!(
                connect(&stranger, listener.card(), &tampered, "wrong key")
                    .await
                    .is_err()
            );
            let mut wrong_nonce = invite.clone();
            wrong_nonce.nonce = "00".repeat(32);
            assert!(
                connect(dialer, listener.card(), &wrong_nonce, "wrong nonce")
                    .await
                    .is_err()
            );
            connect(dialer, listener.card(), &invite, "authenticated hello").await?;
            assert_eq!(task.await??, "authenticated hello");
        }
        Ok(())
    }
}
