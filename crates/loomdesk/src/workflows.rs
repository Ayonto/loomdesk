use crate::{
    clipboard,
    files::{ReceiveFiles, SendFiles},
};
use anyhow::{Result, ensure};
use clap::{Args, ValueEnum};
use loomdesk_core::{Session, WorkflowChannel, Workflows};
use std::path::PathBuf;

#[derive(Args, Default)]
pub struct FileOptions {
    /// Offer a local file after approval. Repeat to send several files.
    #[arg(long, value_name = "PATH")]
    pub send_file: Vec<PathBuf>,
    /// Accept files into this existing local directory. Existing files are skipped.
    #[arg(long, value_name = "DIRECTORY")]
    pub receive_dir: Option<PathBuf>,
}
#[derive(Clone, Copy, ValueEnum)]
pub enum ClipboardMode {
    Send,
    Receive,
    Both,
}

pub struct DesktopWorkflows {
    sending: SendFiles,
    receiving: Option<ReceiveFiles>,
}
impl DesktopWorkflows {
    pub fn new(options: FileOptions) -> Result<Self> {
        let directory = options.receive_dir.map(|p| p.canonicalize()).transpose()?;
        ensure!(
            directory.as_ref().is_none_or(|p| p.is_dir()),
            "receive destination must be a directory"
        );
        let mut sending = SendFiles::default();
        sending.paths = options.send_file;
        Ok(Self {
            sending,
            receiving: directory.map(ReceiveFiles::new),
        })
    }
    pub fn options(&self, host: bool, clipboard: Option<ClipboardMode>) -> Workflows {
        let sending = !self.sending.paths.is_empty();
        let receiving = self.receiving.is_some();
        Workflows {
            clipboard_to_host: host
                || matches!(clipboard, Some(ClipboardMode::Send | ClipboardMode::Both)),
            clipboard_to_viewer: host
                || matches!(
                    clipboard,
                    Some(ClipboardMode::Receive | ClipboardMode::Both)
                ),
            files_to_host: if host { receiving } else { sending },
            files_to_viewer: if host { sending } else { receiving },
        }
    }

    async fn connected(&mut self, session: &Session, host: bool) -> Result<()> {
        let w = session.workflows();
        let channel = async |lane: WorkflowChannel| -> Result<_> {
            if lane.enabled(w) {
                Ok(Some(session.workflow_channel(lane).await?))
            } else {
                Ok(None)
            }
        };
        let clip = channel(WorkflowChannel::Clipboard).await?;
        let uploads = channel(WorkflowChannel::FilesToHost).await?;
        let downloads = channel(WorkflowChannel::FilesToViewer).await?;
        let (outgoing, incoming) = if host {
            (downloads, uploads)
        } else {
            (uploads, downloads)
        };
        let sync_clipboard = async {
            if let Some((send, recv)) = clip {
                let (tx, rx) = if host {
                    (w.clipboard_to_viewer, w.clipboard_to_host)
                } else {
                    (w.clipboard_to_host, w.clipboard_to_viewer)
                };
                report(
                    "Clipboard sync",
                    clipboard::run(send, recv, tx, rx, host).await,
                    session,
                );
            }
        };
        let upload = async {
            if let Some((send, recv)) = outgoing {
                report(
                    "File sending",
                    self.sending.run(&session.connection, send, recv).await,
                    session,
                );
            }
        };
        let download = async {
            if let Some((send, recv)) = incoming
                && let Some(files) = &mut self.receiving
            {
                report("File receiving", files.run(send, recv).await, session);
            }
        };
        tokio::join!(sync_clipboard, upload, download);
        Ok(())
    }
    pub async fn run(&mut self, session: &Session, host: bool) {
        report(
            "Desktop workflows",
            self.connected(session, host).await,
            session,
        );
        std::future::pending::<()>().await;
    }
}
fn report(operation: &str, result: Result<()>, session: &Session) {
    if let Err(err) = result
        && session.connection.close_reason().is_none()
    {
        eprintln!("{operation} stopped: {err}. Desktop sharing continues.");
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use loomdesk_core::{Identity, Listener, view_with_workflows};

    pub async fn pair(requested: Workflows, allowed: Workflows) -> Result<(Session, Session)> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        let listener = Listener::bind_desktop(&host, viewer.card(), "127.0.0.1:0".parse()?, None)?;
        let invite = listener.invitation().clone();
        tokio::try_join!(
            async {
                listener
                    .desktop_request()
                    .await?
                    .approve_workflows(false, allowed)
                    .await
            },
            view_with_workflows(&viewer, host.card(), &invite, requested)
        )
    }

    #[tokio::test]
    async fn directions_need_both_request_and_approval() -> Result<()> {
        let requested = Workflows {
            clipboard_to_host: true,
            files_to_host: true,
            ..Default::default()
        };
        let allowed = Workflows {
            clipboard_to_host: true,
            files_to_viewer: true,
            ..Default::default()
        };
        let (host, viewer) = pair(requested, allowed).await?;
        assert_eq!(
            host.workflows(),
            Workflows {
                clipboard_to_host: true,
                ..Default::default()
            }
        );
        assert_eq!(viewer.workflows(), host.workflows());
        assert!(
            host.workflow_channel(loomdesk_core::WorkflowChannel::FilesToHost)
                .await
                .is_err()
        );
        assert!(
            viewer
                .workflow_channel(loomdesk_core::WorkflowChannel::FilesToViewer)
                .await
                .is_err()
        );
        Ok(())
    }
}
