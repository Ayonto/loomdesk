use crate::workflows::{ClipboardMode, DesktopWorkflows, FileOptions};
use crate::{remote, store, video};
use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use loomdesk_core::{DeviceCard, Listener};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Parser)]
#[command(version, about = "Direct encrypted remote desktop for Windows")]
struct Cli {
    /// Device identity directory (default: %LOCALAPPDATA%\LoomDesk).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(hide = true)]
    GuiWorker,
    /// Export the current user's public device card. Exchange it over a trusted channel.
    Identity {
        #[arg(long)]
        out: PathBuf,
    },
    /// Wait for one encrypted message from the specified device for up to five minutes.
    Listen(Offer),
    /// Share a monitor with one authenticated viewer after local approval.
    Host {
        #[command(flatten)]
        offer: Offer,
        #[command(flatten)]
        capture: remote::Capture,
        #[command(flatten)]
        files: FileOptions,
    },
    /// Request permission to view and control a known Windows host.
    View {
        /// Disable local playback of shared system audio.
        #[arg(long)]
        mute: bool,
        /// Request permission to send, receive, or exchange new clipboard text.
        #[arg(long, value_enum)]
        clipboard: Option<ClipboardMode>,
        #[command(flatten)]
        files: FileOptions,
        #[arg(long)]
        peer: PathBuf,
        #[arg(long)]
        invite: PathBuf,
    },
    /// Dial a known device and require an authenticated receipt.
    Connect {
        #[arg(long)]
        peer: PathBuf,
        #[arg(long)]
        invite: PathBuf,
        #[arg(long, default_value = "Hello from LoomDesk")]
        message: String,
    },
    /// Capture, encode, decode and display a monitor locally. Escape closes the preview.
    Preview(video::Options),
}

#[derive(Args)]
struct Offer {
    #[arg(long)]
    peer: PathBuf,
    #[arg(long, default_value = "127.0.0.1:45455")]
    bind: SocketAddr,
    /// Reachable numeric IP:port, including brackets around IPv6 addresses.
    #[arg(long)]
    advertise: Option<SocketAddr>,
    #[arg(long)]
    invite_out: PathBuf,
}

impl Offer {
    fn listen(&self, id: &loomdesk_core::Identity, desktop: bool) -> Result<(Listener, String)> {
        let peer: DeviceCard = serde_json::from_slice(&store::read(&self.peer)?)?;
        let fingerprint = peer.fingerprint()?;
        println!("Trusted dialer SHA-256  {fingerprint}");
        let bind = if desktop {
            Listener::bind_desktop
        } else {
            Listener::bind
        };
        let server = bind(id, &peer, self.bind, self.advertise)?;
        store::write_new(
            &self.invite_out,
            &serde_json::to_vec_pretty(server.invitation())?,
        )?;
        println!(
            "Invitation to {} written to {} (5 minutes, one use).",
            server.invitation().address(),
            self.invite_out.display()
        );
        Ok((server, fingerprint))
    }
}

pub fn run() -> Result<()> {
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let cli = Cli::parse();
    let cmd = match cli.command {
        None => {
            let executable = std::env::current_exe()?.with_file_name("LoomDesk Desktop.exe");
            let mut launch = std::process::Command::new(executable);
            if let Some(dir) = cli.state_dir {
                launch.arg("--state-dir").arg(dir);
            }
            launch
                .spawn()
                .context("open LoomDesk Desktop from the portable package")?;
            return Ok(());
        }
        Some(Command::Preview(options)) => return video::run(options),
        Some(other) => other,
    };
    let dir = match cli.state_dir {
        Some(dir) => dir,
        None => PathBuf::from(
            std::env::var_os("LOCALAPPDATA")
                .context("LOCALAPPDATA is missing; supply --state-dir")?,
        )
        .join("LoomDesk"),
    };
    let id = store::identity(&dir)?;
    println!("Local device SHA-256  {}", id.card().fingerprint()?);
    // Native Windows tracking loops (e.g. dragging a title bar) can briefly
    // suspend the UI thread. QUIC timers and acknowledgements must keep running.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        match cmd {
            Command::GuiWorker => crate::gui::run(&dir, &id).await,
            Command::Identity { out } => {
                store::write_new(&out, &serde_json::to_vec_pretty(id.card())?)
            }
            Command::Listen(offer) => {
                let (server, _) = offer.listen(&id, false)?;
                println!("Authenticated message  {:?}", server.receive().await?);
                Ok(())
            }
            Command::Host {
                offer,
                capture,
                files,
            } => {
                let workflows = DesktopWorkflows::new(files)?;
                let (server, fingerprint) = offer.listen(&id, true)?;
                remote::host(server, &fingerprint, capture, workflows).await
            }
            Command::View {
                peer,
                invite,
                mute,
                clipboard,
                files,
            } => {
                let workflows = DesktopWorkflows::new(files)?;
                let peer: DeviceCard = serde_json::from_slice(&store::read(&peer)?)?;
                let invite = serde_json::from_slice(&store::read(&invite)?)?;
                println!(
                    "Requesting control. Waiting for host approval from {}.",
                    peer.fingerprint()?
                );
                let requested = workflows.options(false, clipboard);
                let session =
                    loomdesk_core::view_with_workflows(&id, &peer, &invite, requested).await?;
                let granted = session.workflows();
                for (action, wanted, allowed) in [
                    (
                        "Send clipboard text",
                        requested.clipboard_to_host,
                        granted.clipboard_to_host,
                    ),
                    (
                        "Receive clipboard text",
                        requested.clipboard_to_viewer,
                        granted.clipboard_to_viewer,
                    ),
                    ("Send files", requested.files_to_host, granted.files_to_host),
                    (
                        "Receive files",
                        requested.files_to_viewer,
                        granted.files_to_viewer,
                    ),
                ] {
                    if wanted {
                        println!(
                            "{action}: {}.",
                            if allowed {
                                "approved"
                            } else {
                                "unavailable for this session"
                            }
                        );
                    }
                }
                remote::viewer(session, mute, workflows).await
            }
            Command::Connect {
                peer,
                invite,
                message,
            } => {
                let peer: DeviceCard = serde_json::from_slice(&store::read(&peer)?)?;
                let invitation = serde_json::from_slice(&store::read(&invite)?)?;
                println!("Trusted listener SHA-256  {}", peer.fingerprint()?);
                loomdesk_core::connect(&id, &peer, &invitation, &message).await?;
                println!("Authenticated receipt received.");
                Ok(())
            }
            Command::Preview(_) => unreachable!(),
        }
    })
}
