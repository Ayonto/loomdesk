use crate::{
    audio,
    input::{Injector, Monitor},
    quality::Quality,
    session_ui::{BAR, Event, Panel},
    video::{Encoder, add_encoder},
    workflows::DesktopWorkflows,
};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use loomdesk_core::{
    Listener, Session,
    desktop::{Codec, Input, VideoFormat},
};
use std::{
    cell::{Cell, RefCell},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    sync::mpsc,
    time::{MissedTickBehavior, interval, timeout},
};
use windows_sys::Win32::{
    Foundation::RECT,
    UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW},
};

#[derive(Args)]
pub struct Capture {
    #[arg(long, default_value_t = 0)]
    pub monitor: u32,
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u32).range(1..=120))]
    pub fps: u32,
    #[arg(long,value_enum,default_value_t=Encoder::Auto)]
    pub encoder: Encoder,
}

fn tick() -> tokio::time::Interval {
    let mut tick = interval(Duration::from_millis(8));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick
}

pub async fn host(
    listener: Listener,
    peer: &str,
    options: Capture,
    workflows: DesktopWorkflows,
) -> Result<()> {
    let request = listener.desktop_request().await?;
    host_request(request, peer, options, workflows).await
}

pub async fn host_request(
    request: loomdesk_core::PendingDesktop,
    peer: &str,
    options: Capture,
    mut workflows: DesktopWorkflows,
) -> Result<()> {
    let monitor = Monitor::capture_output(options.monitor)?;
    let available = request
        .requested
        .intersection(workflows.options(true, None));
    let mut panel = Panel::request(peer, options.monitor, available)?;
    let mut clock = tick();
    let approval = async {
        loop {
            clock.tick().await;
            let events = panel.poll();
            if events.iter().any(|e| matches!(e, Event::End)) {
                return false;
            }
            if events.iter().any(|e| matches!(e, Event::Allow)) {
                return true;
            }
        }
    };
    let allowed = tokio::select! {
        _=request.disconnected()=>return Ok(()),
        stopped=tokio::signal::ctrl_c()=>{stopped?; false},
        result=timeout(Duration::from_secs(60),approval)=>result.unwrap_or(false),
    };
    if !allowed {
        request.deny().await;
        println!("Request declined.");
        return Ok(());
    }
    let sound = panel.audio_allowed();
    let allowed_workflows = panel.allowed_workflows();
    panel.sharing(peer, options.monitor);
    let mut session = request.approve_workflows(sound, allowed_workflows).await?;
    println!("Host approved screen sharing and input.");
    let mut quality = Quality::default();
    // Dropping these futures kills the owned codec process and releases held input.
    let outcome = loop {
        let result = tokio::select! { biased;
            _=stop_clicked(&mut panel) => break Ok(()),
            stopped=tokio::signal::ctrl_c()=>break stopped.map_err(Into::into),
            _=session.connection.closed() => Ok(()),
            _=sound_task(&session,true,false)=>unreachable!(),
            _=workflows.run(&session,true)=>unreachable!(),
            result=receive_input(&session,monitor) => result,
            result=send_video(&session,monitor,&options,&mut quality) => result,
        };
        // A media stream may report the peer's normal close before closed() wins.
        if session.ended_by_peer() {
            break Ok(());
        }
        if !session.interrupted() {
            break result;
        }
        // The select above has dropped the input injector, encoder and capture device.
        panel.status("Connection interrupted. Waiting up to 20 seconds for the approved viewer.");
        if !resume(&mut session, &mut panel).await? {
            break Ok(());
        }
        ensure!(
            Monitor::capture_output(options.monitor)? == monitor,
            "shared display changed; approval expired"
        );
        panel.sharing(peer, options.monitor);
    };
    session.shutdown().await;
    outcome
}

async fn stop_clicked(panel: &mut Panel) {
    let mut clock = tick();
    loop {
        clock.tick().await;
        if panel.poll().iter().any(|e| matches!(e, Event::End)) {
            return;
        }
    }
}

async fn resume(session: &mut Session, panel: &mut Panel) -> Result<bool> {
    println!("Connection interrupted; reconnecting.");
    tokio::select! { biased;
        _=stop_clicked(panel)=>Ok(false),
        stopped=tokio::signal::ctrl_c()=>{stopped?;Ok(false)}
        result=session.reconnect()=>{result?;println!("Approved session resumed.");Ok(true)}
    }
}

async fn sound_task(session: &Session, host: bool, mute: bool) {
    if session.audio() && !mute {
        let result = if host {
            audio::transmit(session).await
        } else {
            audio::playback(session).await
        };
        if let Err(e) = result
            && session.connection.close_reason().is_none()
        {
            eprintln!("System audio unavailable: {e:#}. Desktop session continues.");
        }
    }
    std::future::pending::<()>().await
}

async fn receive_input(session: &Session, monitor: Monitor) -> Result<()> {
    // A host-initiated stream is created only after local approval. Pre-approval
    // input on a peer-initiated stream is never read or replayed.
    let (mut greeting, mut input) = session.connection.open_bi().await?;
    greeting.write_all(b"input/2").await?;
    let mut injector = Injector::new(monitor);
    let epoch = Instant::now();
    let pulses = async {
        let mut pulse = interval(Duration::from_millis(250));
        pulse.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            pulse.tick().await;
            greeting
                .write_all(&(epoch.elapsed().as_millis() as u64 + 1).to_be_bytes())
                .await?;
        }
    };
    tokio::pin!(pulses);
    let mut health = interval(Duration::from_millis(200));
    let mut last_stamp_ms = 0;
    // read_exact is not cancellation safe. Keep the same read alive across ticks.
    loop {
        let mut bytes = [0; 13];
        {
            let read = input.read_exact(&mut bytes);
            tokio::pin!(read);
            loop {
                tokio::select! {
                    result=&mut pulses=>return result,
                    result=&mut read=>{result.context("input stream ended")?;break;}
                    _ = health.tick() => {
                        if (epoch.elapsed().as_millis() as u64 + 1).saturating_sub(last_stamp_ms) > 1000 {
                            injector.apply(Input::ReleaseAll)?;
                        }
                    }
                }
            }
        }
        let stamp = u64::from_be_bytes(bytes[..8].try_into().unwrap());
        let now = epoch.elapsed().as_millis() as u64 + 1;
        if stamp == 0 || stamp > now || now - stamp > 1000 {
            continue;
        }
        last_stamp_ms = last_stamp_ms.max(stamp);
        let record = bytes[8..].try_into().unwrap();
        if record != [0; 5] {
            injector.apply(Input::parse(record)?)?;
        }
        // Give the Windows stop button and the connection-close future time to run
        // even when many already-buffered records are received together.
        tokio::task::yield_now().await;
    }
}

fn ffmpeg() -> Command {
    let mut cmd = crate::video::ffmpeg_command();
    cmd.creation_flags(0x08000000)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-nostats"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    cmd
}

fn child(cmd: Command) -> Result<Child> {
    tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .context("start FFmpeg beside loomdesk.exe or from PATH")
}

fn format(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264",
        Codec::Vp8 => "ivf",
    }
}

async fn start_encoder(
    options: &Capture,
    codec: Codec,
    quality: &Quality,
    first: &mut [u8],
) -> Result<(Child, usize)> {
    let mut cmd = ffmpeg();
    cmd.args(["-f", "lavfi", "-i"])
        .arg(format!(
            "ddagrab=output_idx={}:framerate={}",
            options.monitor,
            quality.fps(options.fps)
        ))
        .args(["-map", "0:v"]);
    add_encoder(&mut cmd, codec);
    let rate = format!("{}k", quality.kbps());
    cmd.args([
        "-b:v",
        &rate,
        "-maxrate",
        &rate,
        "-bufsize",
        &format!("{}k", quality.kbps() / 2),
        "-g",
    ])
    .arg(quality.fps(options.fps).to_string())
    .args([
        "-fps_mode",
        "cfr",
        "-flush_packets",
        "1",
        "-f",
        format(codec),
        "pipe:1",
    ]);
    let mut worker = child(cmd)?;
    let n = timeout(
        Duration::from_secs(8),
        worker.stdout.as_mut().unwrap().read(first),
    )
    .await
    .context("capture startup timed out")??;
    ensure!(n > 0, "{codec:?} encoder exited before writing video");
    Ok((worker, n))
}

async fn send_video(
    session: &Session,
    monitor: Monitor,
    options: &Capture,
    quality: &mut Quality,
) -> Result<()> {
    let mut buf = vec![0; 32768];
    let mut codec = if options.encoder == Encoder::Vp8 {
        Codec::Vp8
    } else {
        Codec::H264
    };
    let mut baseline = session.connection.rtt();
    loop {
        ensure!(
            Monitor::capture_output(options.monitor)? == monitor,
            "shared display changed; approval expired"
        );
        let (mut encoder, n) = match start_encoder(options, codec, quality, &mut buf).await {
            Err(e) if options.encoder == Encoder::Auto && codec == Codec::H264 => {
                eprintln!("NVENC startup failed ({e:#}). Trying VP8.");
                codec = Codec::Vp8;
                start_encoder(options, codec, quality, &mut buf).await?
            }
            other => other?,
        };
        let mut video = session.connection.open_uni().await?;
        let header = VideoFormat {
            codec,
            width: monitor.width,
            height: monitor.height,
        };
        video.write_all(&header.bytes()).await?;
        video
            .write_all(&(quality.kbps() as u16).to_be_bytes())
            .await?;
        video.write_all(&buf[..n]).await?;
        println!(
            "Streaming {:?} at {}x{}, {} kbps, {} fps.",
            codec,
            monitor.width,
            monitor.height,
            quality.kbps(),
            quality.fps(options.fps)
        );
        let output = encoder.stdout.as_mut().unwrap();
        let waiting = Cell::new(None::<Instant>);
        let waited = Cell::new(Duration::ZERO);
        let pump = async {
            loop {
                let n = output.read(&mut buf).await?;
                ensure!(n != 0, "desktop encoder stopped");
                let start = Instant::now();
                waiting.set(Some(start));
                video.write_all(&buf[..n]).await?;
                waited.set(waited.get() + start.elapsed());
                waiting.set(None);
            }
        };
        let adapt = async {
            let mut before = session.connection.stats();
            let mut time = Instant::now();
            let mut prior_wait = Duration::ZERO;
            loop {
                tokio::time::sleep(Duration::from_millis(750)).await;
                let elapsed = time.elapsed();
                let stats = session.connection.stats();
                let total_wait = waited.get()
                    + waiting
                        .get()
                        .map(|start| start.elapsed())
                        .unwrap_or_default();
                let blocked = total_wait.saturating_sub(prior_wait);
                let kbps = (stats.udp_tx.bytes.saturating_sub(before.udp_tx.bytes) as f64 * 0.008
                    / elapsed.as_secs_f64()) as u64;
                let loss = stats
                    .path
                    .lost_packets
                    .saturating_sub(before.path.lost_packets) as f64
                    / stats
                        .path
                        .sent_packets
                        .saturating_sub(before.path.sent_packets)
                        .max(1) as f64;
                baseline = baseline.min(stats.path.rtt);
                if quality.update(elapsed, kbps, blocked, stats.path.rtt, baseline, loss) {
                    return;
                }
                before = stats;
                prior_wait = total_wait;
                time = Instant::now();
            }
        };
        tokio::select! {
            result=pump=>return result,
            _=adapt=>{}
        }
        // A fresh stream starts with new codec headers and a keyframe. Discard bytes
        // buffered for the stale profile rather than adding them to the latency budget.
        video.reset(2u32.into())?;
    }
}

fn view_size(format: VideoFormat) -> (usize, usize) {
    let mut work = RECT::default();
    let ok =
        unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) };
    let (mw, mh) = if ok != 0 {
        (
            (work.right - work.left - 48).clamp(160, 1920),
            (work.bottom - work.top - 100).clamp(100, 1080),
        )
    } else {
        (1280, 720)
    };
    let scale = (mw as f64 / f64::from(format.width))
        .min(mh as f64 / f64::from(format.height))
        .min(1.0);
    (
        (f64::from(format.width) * scale).round().max(1.) as usize,
        (f64::from(format.height) * scale).round().max(1.) as usize,
    )
}

fn decoder(source: VideoFormat, width: usize, height: usize) -> Result<Child> {
    let mut cmd = ffmpeg();
    cmd.stdin(Stdio::piped())
        .args([
            "-protocol_whitelist",
            "pipe",
            "-threads",
            "1",
            "-probesize",
            "32",
            "-analyzeduration",
            "1",
            "-fpsprobesize",
            "0",
            "-max_pixels",
            &(u32::from(source.width) * u32::from(source.height)).to_string(),
            "-codec_whitelist",
            match source.codec {
                Codec::H264 => "h264",
                Codec::Vp8 => "vp8",
            },
            "-f",
            format(source.codec),
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-vf",
        ])
        .arg(format!("scale={width}:{height},format=bgra"))
        .args([
            "-c:v",
            "rawvideo",
            "-threads",
            "1",
            "-fps_mode",
            "passthrough",
            "-flush_packets",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    child(cmd)
}

pub async fn viewer(
    mut session: Session,
    mute: bool,
    mut workflows: DesktopWorkflows,
) -> Result<()> {
    let outcome = loop {
        let result = tokio::select! {
            result=display(&session)=>result,
            _=sound_task(&session,false,mute)=>unreachable!(),
            _=workflows.run(&session,false)=>unreachable!(),
            stopped=tokio::signal::ctrl_c()=>break stopped.map_err(Into::into),
        };
        if session.ended_by_peer() {
            break Ok(());
        }
        if !session.interrupted() {
            break result;
        }
        let mut panel = Panel::reconnecting_viewer()?;
        if !resume(&mut session, &mut panel).await? {
            break Ok(());
        }
    };
    session.shutdown().await;
    outcome
}

async fn next_video(session: &Session) -> Result<(quinn::RecvStream, VideoFormat, u16)> {
    timeout(Duration::from_secs(20), async {
        loop {
            let mut video = session.connection.accept_uni().await?;
            let mut header = [0; 7];
            if let Err(err) = video.read_exact(&mut header).await {
                if matches!(err, quinn::ReadExactError::ReadError(quinn::ReadError::Reset(code)) if code == 2u32.into()) {
                    continue;
                }
                return Err(err.into());
            }
            let format = VideoFormat::parse(header[..5].try_into().unwrap())?;
            let target = u16::from_be_bytes([header[5], header[6]]);
            return Ok((video, format, target));
        }
    })
    .await
    .context("host video startup timed out")?
}

struct Screen {
    panel: RefCell<Panel>,
    frames: Cell<u64>,
    width: usize,
    height: usize,
}
async fn decode_segment(
    session: &Session,
    mut video: quinn::RecvStream,
    fmt: VideoFormat,
    kbps: u16,
    screen: &Screen,
) -> Result<()> {
    let (width, height) = (screen.width, screen.height);
    let mut worker = decoder(fmt, width, height)?;
    let mut pipe = worker.stdin.take().unwrap();
    let mut raw = worker.stdout.take().unwrap();
    // Stop the decoder before closing its pipes during an ordinary session exit.
    let _decoder_process = worker;
    let feed = async {
        let mut buf = vec![0; 32768];
        loop {
            match video.read(&mut buf).await {
                Ok(Some(n)) => pipe.write_all(&buf[..n]).await?,
                Err(quinn::ReadError::Reset(code)) if code == 2u32.into() => return Ok(()),
                Ok(None) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    };
    let mut back = vec![0xeeeeeeu32; width * (height + BAR)];
    let mut offset = 0;
    let mut frames = 0u64;
    let mut measured = Instant::now();
    let mut count = 0;
    tokio::pin!(feed);
    loop {
        let pixels = bytemuck::cast_slice_mut::<u32, u8>(&mut back[width * BAR..]);
        tokio::select! { biased;
            result = &mut feed => return result,
            result = raw.read(&mut pixels[offset..]) => {
                let n = result?;
                if n == 0 { bail!("desktop decoder exited"); }
                offset += n;
                if offset == pixels.len() {
                    screen.panel.borrow_mut().frame(&mut back)?;
                    screen.frames.set(screen.frames.get()+1);
                    frames += 1;
                    count += 1;
                    offset = 0;
                    if frames == 1 {
                        println!("First remote frame displayed ({width}x{height}).");
                    }
                    if frames == 1 || measured.elapsed() >= Duration::from_secs(1) {
                        let fps = if frames == 1 { String::new() } else {
                            format!("  |  {:.0} fps", count as f64 / measured.elapsed().as_secs_f64())
                        };
                        screen.panel.borrow().status(&format!("{}x{}  |  {:?}{fps}  |  {kbps} kbps  |  RTT {} ms",
                            fmt.width, fmt.height, fmt.codec, session.connection.rtt().as_millis()));
                        measured = Instant::now();
                        count = 0;
                    }
                }
            }
        }
    }
}

async fn display(session: &Session) -> Result<()> {
    let first = next_video(session).await?;
    let (width, height) = view_size(first.1);
    let screen = Screen {
        panel: RefCell::new(Panel::viewer(width, height)?),
        width,
        height,
        frames: Cell::new(0),
    };
    let render = async {
        let mut segment = first;
        loop {
            decode_segment(session, segment.0, segment.1, segment.2, &screen).await?;
            segment = next_video(session).await?;
        }
    };
    let stamp = Cell::new(0u64);
    let (queue, mut commands) = mpsc::channel::<(u64, Input)>(256);
    let control = async {
        let (mut input, mut greeting) = session.connection.accept_bi().await?;
        let mut tag = [0; 7];
        greeting.read_exact(&mut tag).await?;
        ensure!(&tag == b"input/2", "unsupported input channel");
        input.set_priority(10)?;
        loop {
            // Read complete timestamps in a persistent future. Other input can
            // be transmitted while a fragmented heartbeat is in flight.
            let read = async {
                let mut beat = [0; 8];
                greeting.read_exact(&mut beat).await?;
                Ok::<_, quinn::ReadExactError>(beat)
            };
            tokio::pin!(read);
            loop {
                let mut packet = [0u8; 13];
                tokio::select! {
                    result = &mut read => {
                        let beat = result?;
                        stamp.set(u64::from_be_bytes(beat));
                        packet[..8].copy_from_slice(&beat);
                        input.write_all(&packet).await?;
                        break;
                    }
                    cmd = commands.recv() => {
                        let (time, event) = cmd.context("input queue closed")?;
                        packet[..8].copy_from_slice(&time.to_be_bytes());
                        packet[8..].copy_from_slice(&event.bytes());
                        input.write_all(&packet).await?;
                    }
                }
            }
        }
    };
    let mut clock = tick();
    tokio::pin!(render, control);
    loop {
        tokio::select! { biased;
            _ = clock.tick() => {
                let mut panel = screen.panel.borrow_mut();
                for event in panel.poll() {
                    match event {
                        Event::End => {
                            session.connection.close(0u32.into(), b"viewer ended session");
                            return Ok(());
                        }
                        Event::Input(event) if screen.frames.get() > 0 && stamp.get() != 0
                            && (panel.focused() || event == Input::ReleaseAll) => {
                            queue.try_send((stamp.get(), event)).context("input queue full or closed")?;
                        }
                        _ => {}
                    }
                }
            }
            _ = session.connection.closed() => return Ok(()),
            result = &mut control => return result,
            result = &mut render => return result,
        }
    }
}
