#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod gui;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod quality;
#[cfg(windows)]
mod remote;
#[cfg(windows)]
mod session_ui;
#[cfg(windows)]
mod store;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod workflows;

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    app::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The LoomDesk CLI requires Windows.");
    std::process::exit(1);
}
