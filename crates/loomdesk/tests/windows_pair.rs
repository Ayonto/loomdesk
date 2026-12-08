#![cfg(windows)]

use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn cli(dir: &Path, profile: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_loomdesk"));
    cmd.current_dir(dir).args(["--state-dir", profile]);
    cmd
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn persisted_devices_pair_over_ipv4_and_ipv6() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    for (profile, card) in [("a", "a.card"), ("b", "b.card"), ("a", "a-again.card")] {
        let run = cli(root, profile)
            .args(["identity", "--out", card])
            .output()?;
        ensure!(
            run.status.success(),
            "identity: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    assert_eq!(
        fs::read(root.join("a.card"))?,
        fs::read(root.join("a-again.card"))?
    );
    assert_ne!(
        fs::read(root.join("a.card"))?,
        fs::read(root.join("b.card"))?
    );
    for (listener, dialer, address) in [("a", "b", "127.0.0.1:0"), ("b", "a", "[::1]:0")] {
        let invite = format!("{listener}.invite");
        let mut host = Process(
            cli(root, listener)
                .args([
                    "listen",
                    "--bind",
                    address,
                    "--peer",
                    &format!("{dialer}.card"),
                    "--invite-out",
                    &invite,
                ])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join(&invite).exists() {
            ensure!(
                host.0.try_wait()?.is_none() && Instant::now() < deadline,
                "listener failed to offer an invitation"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let run = cli(root, dialer)
            .args([
                "connect",
                "--peer",
                &format!("{listener}.card"),
                "--invite",
                &invite,
                "--message",
                "test receipt",
            ])
            .output()?;
        ensure!(
            run.status.success(),
            "connector: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        ensure!(String::from_utf8_lossy(&run.stdout).contains("Authenticated receipt received."));
        let deadline = Instant::now() + Duration::from_secs(5);
        while host.0.try_wait()?.is_none() {
            ensure!(Instant::now() < deadline, "used invitation still listening");
            thread::sleep(Duration::from_millis(10));
        }
        ensure!(host.0.wait()?.success());
        let mut output = String::new();
        std::io::Read::read_to_string(
            &mut host.0.stdout.take().context("host stdout")?,
            &mut output,
        )?;
        ensure!(output.contains("Authenticated message  \"test receipt\""));
    }
    Ok(())
}
