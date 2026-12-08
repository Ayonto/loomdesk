use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use loomdesk_core::desktop::Codec;
use minifb::{Key, Window, WindowOptions};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, ErrorKind, Read},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum Encoder {
    Auto,
    Nvenc,
    Vp8,
}

#[derive(Args)]
pub struct Options {
    /// DXGI output index on the default adapter, starting at zero.
    #[arg(long, default_value_t = 0)]
    monitor: u32,
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..=120))]
    fps: u32,
    /// End after this many encoded frames. Otherwise close the window or press Escape.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    frames: Option<u32>,
    #[arg(long, value_enum, default_value_t = Encoder::Auto)]
    encoder: Encoder,
}

// Encoding uses the native desktop size. Scale and letterbox only the decoded preview.
const WIDTH: usize = 960;
const HEIGHT: usize = 540;

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn ffmpeg_command() -> Command {
    if let Ok(exe) = std::env::current_exe() {
        let bundled = exe.with_file_name("ffmpeg.exe");
        if bundled.is_file() {
            return Command::new(bundled);
        }
    }
    Command::new("ffmpeg")
}

fn start(options: &Options, encoder: Encoder) -> Result<Worker> {
    let mut cmd = ffmpeg_command();
    cmd.creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "-nostdin",
            "-hide_banner",
            "-nostats",
            "-debug_ts",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!(
            "ddagrab=output_idx={}:framerate={}",
            options.monitor, options.fps
        ))
        .args(["-map", "0:v"]);
    add_encoder(
        &mut cmd,
        match encoder {
            Encoder::Nvenc => Codec::H264,
            Encoder::Vp8 => Codec::Vp8,
            Encoder::Auto => unreachable!(),
        },
    );
    if let Some(frames) = options.frames {
        cmd.arg("-frames:v").arg(frames.to_string());
    }
    // The decoder consumes packets from encoder 0:0. Only decoded BGRA reaches the pipe.
    cmd.args(["-b:v", "12M", "-fps_mode", "passthrough", "-f", "null", "NUL",
        "-threads", "1", "-dec", "0:0", "-filter_complex"])
        .arg(format!("[dec:0]scale={WIDTH}:{HEIGHT}:force_original_aspect_ratio=decrease,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=bgra[preview]"))
        .args(["-map", "[preview]", "-c:v", "rawvideo", "-threads", "1", "-fps_mode",
            "passthrough", "-f", "rawvideo", "pipe:1"]);
    Ok(Worker(cmd.spawn().context(
        "start FFmpeg beside loomdesk.exe or from PATH (requires ddagrab and loopback decoding)",
    )?))
}

pub(crate) fn add_encoder(cmd: &mut Command, codec: Codec) {
    match codec {
        Codec::H264 => {
            cmd.args([
                "-c:v",
                "h264_nvenc",
                "-profile:v",
                "main",
                "-preset",
                "p1",
                "-tune",
                "ull",
                "-zerolatency",
                "1",
                "-delay",
                "0",
                "-bf",
                "0",
            ]);
        }
        Codec::Vp8 => {
            cmd.args([
                "-vf",
                "hwdownload,format=bgra,format=yuv420p",
                "-c:v",
                "libvpx",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-lag-in-frames",
                "0",
                "-auto-alt-ref",
                "0",
                "-threads",
                "4",
            ]);
        }
    }
}

// Tenths of a millisecond. Fixed memory even when the preview runs for hours.
struct Histogram {
    bins: [u64; 2001],
    count: u64,
}
impl Default for Histogram {
    fn default() -> Self {
        Self {
            bins: [0; 2001],
            count: 0,
        }
    }
}
impl Histogram {
    fn record(&mut self, ms: f64) {
        if ms.is_finite() && ms >= 0.0 {
            self.bins[((ms * 10.0).round() as usize).min(2000)] += 1;
            self.count += 1;
        }
    }
    fn percentile(&self, percent: u64) -> String {
        let wanted = (self.count * percent).div_ceil(100);
        let mut seen = 0;
        for (i, n) in self.bins.iter().enumerate() {
            seen += n;
            if seen >= wanted {
                return if i == 2000 {
                    ">=200".into()
                } else {
                    format!("{:.1}", i as f64 / 10.0)
                };
            }
        }
        unreachable!()
    }
    fn print(&self, label: &str) {
        if self.count > 0 {
            println!(
                "{label:<38} p50 {:>6} ms   p95 {:>6} ms   n={}",
                self.percentile(50),
                self.percentile(95),
                self.count
            );
        }
    }
}

#[derive(Default)]
struct Timings {
    capture_interval: Histogram,
    encode: Histogram,
    decode: Histogram,
    post_decode: Histogram,
    raw_ready: Histogram,
    previous_pts: Option<f64>,
    details: VecDeque<String>,
    input: Option<String>,
}

fn latency(line: &str, marker: &str) -> Option<f64> {
    line.split_once("latency(")?
        .1
        .split_once(marker)?
        .1
        .split_once("ms")?
        .0
        .trim()
        .parse()
        .ok()
}

impl Timings {
    fn observe(&mut self, line: &str) {
        if line.contains("demuxer ->") {
            if let Some(pts) = line
                .split_once("pkt_pts_time:")
                .and_then(|(_, tail)| tail.split_whitespace().next()?.parse::<f64>().ok())
                && let Some(last) = self.previous_pts.replace(pts)
            {
                self.capture_interval.record((pts - last) * 1000.0);
            }
        } else if line.contains("muxer <-") {
            if line.contains("vost#0:0/") {
                if let Some(ms) = latency(line, " encode ") {
                    self.encode.record(ms);
                }
            } else if line.contains("vost#1:0/") {
                if let Some(ms) = latency(line, " decode ") {
                    self.decode.record(ms);
                }
                if let Some(ms) = latency(line, " filter ") {
                    self.post_decode.record(ms);
                }
                if let Some(ms) = latency(line, "total:") {
                    self.raw_ready.record(ms);
                }
            }
        } else if line.contains("Video: wrapped_avframe") {
            self.input = Some(line.trim().to_owned());
        }
        // Retain the first actionable backend errors even if teardown is verbose.
        if !line.contains(" -> ") && !line.contains(" <- ") && !line.contains(" filter") {
            if self.details.len() == 20 {
                self.details.pop_front();
            }
            self.details.push_back(line.to_owned());
        }
    }
}

fn read_frame(input: &mut impl Read, pixels: &mut [u32]) -> std::io::Result<Option<Duration>> {
    let bytes = bytemuck::cast_slice_mut(pixels);
    let (first, rest) = bytes.split_at_mut(1);
    // EOF on a frame boundary is normal. A partial frame is an error.
    loop {
        match input.read(first) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let started = Instant::now();
    input.read_exact(rest)?;
    Ok(Some(started.elapsed()))
}

fn show(
    window: &mut Window,
    front: &mut Option<Vec<u32>>,
    options: &Options,
    encoder: Encoder,
    displayed: &mut u64,
) -> Result<()> {
    let mut worker = start(options, encoder)?;
    let mut raw = worker.0.stdout.take().unwrap();
    let log = worker.0.stderr.take().unwrap();
    let diagnostic = thread::spawn(move || {
        let mut stats = Timings::default();
        for line in BufReader::new(log).lines().map_while(Result::ok) {
            stats.observe(&line);
        }
        stats
    });
    let (frames_tx, frames_rx) = mpsc::sync_channel(1);
    let (free_tx, free_rx) = mpsc::channel();
    for _ in 0..2 {
        free_tx.send(vec![0u32; WIDTH * HEIGHT])?;
    }
    let reader = thread::spawn(move || -> std::io::Result<()> {
        while let Ok(mut pixels) = free_rx.recv() {
            let Some(read_time) = read_frame(&mut raw, &mut pixels)? else {
                break;
            };
            if frames_tx.send((pixels, read_time)).is_err() {
                break;
            }
        }
        Ok(())
    });
    println!("Local preview using {encoder:?}. Press Escape or close the window to stop.");
    let mut present = Histogram::default();
    let mut pipe_copy = Histogram::default();
    let mut present_interval = Histogram::default();
    let mut first_frame = None;
    let mut last_frame = None;
    let mut cancelled = false;
    let ui_result = loop {
        if !window.is_open() || window.is_key_down(Key::Escape) {
            cancelled = true;
            break Ok(());
        }
        match frames_rx.recv_timeout(Duration::from_millis(8)) {
            Ok((pixels, read_time)) => {
                pipe_copy.record(read_time.as_secs_f64() * 1000.0);
                let begin = Instant::now();
                if let Err(e) = window.update_with_buffer(&pixels, WIDTH, HEIGHT) {
                    break Err(e);
                }
                let now = Instant::now();
                present.record((now - begin).as_secs_f64() * 1000.0);
                first_frame.get_or_insert(now);
                if let Some(previous) = last_frame.replace(now) {
                    present_interval.record((now - previous).as_secs_f64() * 1000.0);
                }
                *displayed += 1;
                // The Win32 paint handler can redraw the last submitted buffer
                // between frames. Recycle it only after submitting its successor.
                if let Some(old) = front.replace(pixels) {
                    let _ = free_tx.send(old);
                }
            }
            Err(RecvTimeoutError::Timeout) => window.update(),
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    drop(frames_rx);
    drop(free_tx);
    if cancelled || ui_result.is_err() {
        let _ = worker.0.kill();
    }
    let status = worker.0.wait()?;
    let read_result = reader
        .join()
        .map_err(|_| anyhow::anyhow!("frame reader stopped"))?;
    let timings = diagnostic
        .join()
        .map_err(|_| anyhow::anyhow!("timing reader stopped"))?;
    ui_result?;
    if !cancelled {
        if !status.success() || *displayed == 0 {
            bail!(
                "FFmpeg exited {status} after {displayed} displayed frames:\n{}",
                timings.details.into_iter().collect::<Vec<_>>().join("\n")
            );
        }
        read_result.context("incomplete decoded frame")?;
        if let Some(expected) = options.frames {
            ensure!(
                *displayed == u64::from(expected),
                "expected {expected} frames, displayed {displayed}"
            );
        }
    }
    if let Some(source) = timings.input {
        println!("{source}");
    }
    println!("Displayed {displayed} decoded frames at {WIDTH}x{HEIGHT}.");
    if let (Some(first), Some(last)) = (first_frame, last_frame) {
        let elapsed = (last - first).as_secs_f64();
        if elapsed > 0.0 {
            println!(
                "Presentation rate {:.1} fps",
                (*displayed - 1) as f64 / elapsed
            );
        }
    }
    timings
        .capture_interval
        .print("DXGI frame timestamp interval");
    timings.encode.print("Codec encode");
    timings.decode.print("Codec decode");
    timings
        .post_decode
        .print("Preview scale and color conversion");
    timings.raw_ready.print("Capture output to BGRA mux input");
    pipe_copy.print("BGRA pipe read after first byte");
    present.print("Window buffer submission");
    present_interval.print("Window submission interval");
    Ok(())
}

pub fn run(options: Options) -> Result<()> {
    let mut front = None;
    let mut window = Window::new(
        "LoomDesk — Local preview",
        WIDTH,
        HEIGHT,
        WindowOptions::default(),
    )
    .context("create preview window in the interactive Windows session")?;
    window.set_target_fps(0);
    let mut displayed = 0;
    if options.encoder == Encoder::Auto {
        match show(
            &mut window,
            &mut front,
            &options,
            Encoder::Nvenc,
            &mut displayed,
        ) {
            Err(e) if displayed == 0 => eprintln!("NVENC unavailable: {e:#}\nTrying software VP8."),
            result => return result,
        }
        show(
            &mut window,
            &mut front,
            &options,
            Encoder::Vp8,
            &mut displayed,
        )
    } else {
        show(
            &mut window,
            &mut front,
            &options,
            options.encoder,
            &mut displayed,
        )
    }
}
