use anyhow::{Context, Result, ensure};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::SeekFrom,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
};

const CHUNK: usize = 16 * 1024;
const ACCEPT: u8 = 1;
const SAVED: u8 = 2;
const SKIP: u8 = 3;

// A peer supplies one leaf name. Only the receiver supplies the directory.
fn safe_name(name: &str) -> bool {
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return false;
    }
    !["COM", "LPT"].iter().any(|p| {
        base.strip_prefix(p).is_some_and(|s| {
            matches!(
                s,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    index: u32,
    name: String,
    size: u64,
    digest: [u8; 32],
}

struct Source {
    file: File,
    offer: Offer,
}
impl Source {
    async fn open(path: &Path, index: u32) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| safe_name(n))
            .context("unsupported file name")?
            .to_owned();
        // Hold the same read-only handle through hash, transfer and resume. On
        // Windows the share mode also prevents modification and replacement.
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).share_mode(1);
        let mut file = tokio::fs::OpenOptions::from(opts).open(path).await?;
        let meta = file.metadata().await?;
        ensure!(meta.is_file(), "source must be a regular file");
        let mut hash = Sha256::new();
        let mut bytes = vec![0; 64 * 1024];
        loop {
            let n = file.read(&mut bytes).await?;
            if n == 0 {
                break;
            }
            hash.update(&bytes[..n]);
        }
        Ok(Self {
            file,
            offer: Offer {
                index,
                name,
                size: meta.len(),
                digest: hash.finalize().into(),
            },
        })
    }
}

#[derive(Default)]
pub struct SendFiles {
    pub paths: Vec<PathBuf>,
    index: usize,
    current: Option<Source>,
}

impl SendFiles {
    pub async fn run(
        &mut self,
        conn: &Connection,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        send.set_priority(-10)?;
        let mut buf = vec![0; CHUNK];
        while let Some(path) = self.paths.get(self.index) {
            if self.current.is_none() {
                match Source::open(path, self.index.try_into()?).await {
                    Ok(src) => self.current = Some(src),
                    Err(_) => {
                        eprintln!(
                            "Skipping unreadable or unsupported send file #{}.",
                            self.index + 1
                        );
                        self.index += 1;
                        continue;
                    }
                }
            }
            let src = self.current.as_mut().unwrap();
            let bytes = serde_json::to_vec(&src.offer)?;
            send.write_all(&(u32::try_from(bytes.len())?).to_be_bytes())
                .await?;
            send.write_all(&bytes).await?;
            let mut reply = recv.read_u8().await?;
            if reply == ACCEPT {
                let offset = recv.read_u64().await?;
                ensure!(offset <= src.offer.size, "invalid file resume offset");
                src.file.seek(SeekFrom::Start(offset)).await?;
                if offset != 0 {
                    println!(
                        "Resuming outgoing file #{} at byte {offset}.",
                        self.index + 1
                    );
                }
                let mut remaining = src.offer.size - offset;
                while remaining > 0 {
                    let n = remaining.min(CHUNK as u64) as usize;
                    src.file.read_exact(&mut buf[..n]).await?;
                    send.write_all(&buf[..n]).await?;
                    remaining -= n as u64;
                    // Reserve most of the estimated window for video and input.
                    let path = conn.stats().path;
                    let delay = conn.rtt().as_secs_f64() * 4. * n as f64 / path.cwnd.max(1) as f64;
                    tokio::time::sleep(Duration::from_secs_f64(delay.clamp(0.003, 0.25))).await;
                }
                reply = recv.read_u8().await?;
            }
            ensure!(matches!(reply, SAVED | SKIP), "invalid transfer receipt");
            println!(
                "Outgoing file #{} {}.",
                self.index + 1,
                if reply == SAVED {
                    "verified by receiver"
                } else {
                    "declined by receiver"
                }
            );
            self.index += 1;
            self.current = None;
        }
        send.finish()?;
        Ok(())
    }
}

struct Partial {
    offer: Offer,
    temp: NamedTempFile,
    writer: File,
    hash: Sha256,
    offset: u64,
}
pub struct ReceiveFiles {
    directory: PathBuf,
    current: Option<Partial>,
    // The final receipt can be lost. Repeat it for the identical offer.
    last: Option<(Offer, u8)>,
}
impl ReceiveFiles {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            current: None,
            last: None,
        }
    }
    async fn prepare(&mut self, offer: &Offer) -> Result<u8> {
        if let Some((previous, receipt)) = &self.last {
            if previous == offer {
                return Ok(*receipt);
            }
            ensure!(offer.index > previous.index, "stale transfer offer");
        }
        if let Some(part) = &self.current {
            ensure!(
                &part.offer == offer,
                "resumed file does not match the offer"
            );
            return Ok(ACCEPT);
        }
        ensure!(safe_name(&offer.name), "invalid destination name");
        match tokio::fs::symlink_metadata(self.directory.join(&offer.name)).await {
            Ok(_) => {
                self.last = Some((offer.clone(), SKIP));
                return Ok(SKIP);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let temp = tempfile::Builder::new()
            .prefix(".loomdesk-")
            .suffix(".part")
            .tempfile_in(&self.directory)?;
        let writer = File::from_std(temp.reopen()?);
        self.current = Some(Partial {
            offer: offer.clone(),
            temp,
            writer,
            hash: Sha256::new(),
            offset: 0,
        });
        Ok(ACCEPT)
    }
    pub async fn run(&mut self, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
        let mut buf = vec![0; CHUNK];
        loop {
            let mut length = [0; 4];
            let Some(n) = recv.read(&mut length).await? else {
                return Ok(());
            };
            recv.read_exact(&mut length[n..]).await?;
            let len = u32::from_be_bytes(length) as usize;
            ensure!((1..=4096).contains(&len), "invalid offer length");
            let mut bytes = vec![0; len];
            recv.read_exact(&mut bytes).await?;
            let offer: Offer = serde_json::from_slice(&bytes)?;
            let response = self.prepare(&offer).await?;
            send.write_all(&[response]).await?;
            if response != ACCEPT {
                continue;
            }
            let part = self.current.as_mut().unwrap();
            // An async disk write may have been interrupted after writing only a
            // prefix. Re-seek to the last byte covered by our hash before retry.
            part.writer.seek(SeekFrom::Start(part.offset)).await?;
            send.write_all(&part.offset.to_be_bytes()).await?;
            while part.offset < offer.size {
                let n = (offer.size - part.offset).min(CHUNK as u64) as usize;
                recv.read_exact(&mut buf[..n]).await?;
                part.writer.write_all(&buf[..n]).await?;
                part.hash.update(&buf[..n]);
                part.offset += n as u64;
                if part.offset == CHUNK as u64 || part.offset.is_multiple_of(16 * 1024 * 1024) {
                    println!(
                        "Incoming file #{} received {} of {} bytes.",
                        offer.index as u64 + 1,
                        part.offset,
                        offer.size
                    );
                }
            }
            part.writer.flush().await?;
            part.writer.sync_all().await?;
            let part = self.current.take().unwrap();
            drop(part.writer);
            let digest: [u8; 32] = part.hash.finalize().into();
            let receipt = if digest != offer.digest {
                eprintln!("File failed integrity verification.");
                SKIP
            } else if part
                .temp
                .persist_noclobber(self.directory.join(&offer.name))
                .is_err()
            {
                eprintln!("Could not publish received file without overwriting.");
                SKIP
            } else {
                println!("Incoming file verified and saved ({} bytes).", offer.size);
                SAVED
            };
            self.last = Some((offer, receipt));
            send.write_all(&[receipt]).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loomdesk_core::Workflows;
    #[test]
    fn peer_can_supply_only_a_windows_leaf_name() {
        for name in [
            "",
            ".",
            "..",
            "../out",
            r"sub\file",
            "C:foo",
            "file:stream",
            "CON",
            "NUL.txt",
            "AUX .log",
            "LPT¹.txt",
            "bad.",
            "a ",
            "a\nb",
            r"\\?\C:\foo",
        ] {
            assert!(!safe_name(name), "{name:?}");
        }
        assert!(safe_name("তারিখ 2026.txt"));
        assert!(safe_name("catalog.v2.pdf"));
    }
    #[tokio::test]
    async fn ending_a_transfer_discards_staging_and_rejects_changed_offers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut receiver = ReceiveFiles::new(dir.path().to_owned());
        let mut offer = Offer {
            index: 0,
            name: "incomplete.bin".to_owned(),
            size: 15,
            digest: [0; 32],
        };
        assert_eq!(receiver.prepare(&offer).await?, ACCEPT);
        assert!(!dir.path().join(&offer.name).exists());
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        offer.digest = [1; 32];
        assert!(receiver.prepare(&offer).await.is_err());
        drop(receiver);
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 0);
        Ok(())
    }
    #[tokio::test]
    async fn corrupt_files_are_discarded_and_final_receipts_are_idempotent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut receiver = ReceiveFiles::new(dir.path().to_owned());
        let grant = Workflows {
            files_to_host: true,
            ..Default::default()
        };
        let (host, viewer) = crate::workflows::tests::pair(grant, grant).await?;
        let ((hs, hr), (mut send, mut recv)) = tokio::try_join!(
            host.workflow_channel(loomdesk_core::WorkflowChannel::FilesToHost),
            viewer.workflow_channel(loomdesk_core::WorkflowChannel::FilesToHost)
        )?;
        let offer = Offer {
            index: 0,
            name: "empty.bin".into(),
            size: 0,
            digest: Sha256::digest([]).into(),
        };
        let exchange = async {
            for (index, expected) in [(0, SAVED), (0, SAVED), (1, SKIP)] {
                let mut item = offer.clone();
                item.index = index;
                if index == 1 {
                    item.name = "wrong.bin".into();
                    item.digest = [0; 32];
                }
                let bytes = serde_json::to_vec(&item)?;
                send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
                send.write_all(&bytes).await?;
                let mut response = recv.read_u8().await?;
                if response == ACCEPT {
                    assert_eq!(recv.read_u64().await?, 0);
                    response = recv.read_u8().await?;
                }
                assert_eq!(response, expected);
            }
            send.finish()?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(receiver.run(hs, hr), exchange)?;
        assert_eq!(std::fs::read(dir.path().join("empty.bin"))?, b"");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
