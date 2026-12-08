//! System playback loopback only. All WASAPI calls run on the session runtime's
//! single OS thread. Dropping a session stops the device and discards queued audio.
use anyhow::{Context, Result, ensure};
use loomdesk_core::Session;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use std::{
    collections::{BTreeMap, VecDeque},
    ptr,
    time::Duration,
};
use tokio::time::{MissedTickBehavior, interval};
use windows::Win32::{Media::Audio::*, System::Com::*};

const RATE: u32 = 48_000;
const FRAMES: usize = 960; // 20 ms, interleaved stereo
const SAMPLES: usize = FRAMES * 2;
const MAX_PACKET: usize = 512;

struct Apartment(bool);
impl Apartment {
    fn enter() -> Result<Self> {
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if status == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        status.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct Device {
    client: IAudioClient,
    _apartment: Apartment,
}
impl Device {
    fn open(loopback: bool) -> Result<Self> {
        let apartment = Apartment::enter()?;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let client = unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let endpoint = devices
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default Windows playback device")?;
            let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                | if loopback {
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                } else {
                    0
                };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 800_000, 0, &fmt, None)?;
            client
        };
        Ok(Self {
            client,
            _apartment: apartment,
        })
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

fn audio_tick() -> tokio::time::Interval {
    let mut tick = interval(Duration::from_millis(5));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick
}

fn read_capture(source: &IAudioCaptureClient, samples: &mut VecDeque<i16>) -> Result<()> {
    // GetBuffer's memory is valid until ReleaseBuffer. Copy a bounded WASAPI
    // packet before releasing it; a silent buffer is allowed to have a null pointer.
    unsafe {
        while source.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
            source.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize * 2;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if n > RATE as usize * 2 || (!silent && data.is_null() && n != 0) {
                source.ReleaseBuffer(frames)?;
                anyhow::bail!("invalid WASAPI capture buffer");
            }
            if silent {
                samples.extend(std::iter::repeat_n(0, n));
            } else if n > 0 {
                samples.extend(std::slice::from_raw_parts(data.cast::<i16>(), n));
            }
            source.ReleaseBuffer(frames)?;
        }
    }
    Ok(())
}

pub async fn transmit(session: &Session) -> Result<()> {
    let device = Device::open(true)?;
    let source: IAudioCaptureClient = unsafe { device.client.GetService()? };
    let mut codec = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
    codec.set_bitrate(Bitrate::Bits(64_000))?;
    let mut samples = VecDeque::with_capacity(SAMPLES * 4);
    let mut sequence = 0u64;
    let mut tick = audio_tick();
    let mut frame = [0i16; SAMPLES];
    unsafe {
        device.client.Start()?;
    }
    println!("Sharing Windows system audio (Opus stereo).");
    loop {
        tick.tick().await;
        read_capture(&source, &mut samples)?;
        while samples.len() >= SAMPLES * 4 {
            samples.drain(..SAMPLES);
            sequence += 1;
        }
        while samples.len() >= SAMPLES {
            for (out, sample) in frame.iter_mut().zip(samples.drain(..SAMPLES)) {
                *out = sample;
            }
            let mut packet = vec![0; MAX_PACKET];
            packet[..8].copy_from_slice(&sequence.to_be_bytes());
            let n = codec.encode(&frame, &mut packet[8..])?;
            packet.truncate(n + 8);
            session.connection.send_datagram(packet.into())?;
            sequence += 1;
        }
    }
}

#[derive(Default)]
struct Jitter {
    packets: BTreeMap<u64, Vec<u8>>,
    next: Option<u64>,
    last: Option<u64>,
}
impl Jitter {
    fn insert(&mut self, packet: &[u8]) {
        if !(9..=MAX_PACKET).contains(&packet.len()) {
            return;
        }
        let seq = u64::from_be_bytes(packet[..8].try_into().unwrap());
        if seq == u64::MAX || self.last.is_some_and(|n| seq <= n) {
            return;
        }
        self.packets
            .entry(seq)
            .or_insert_with(|| packet[8..].to_vec());
        if self.packets.len() > 4 {
            self.packets.pop_first();
            self.next = self.packets.keys().next().copied();
        }
    }
    fn frame(&mut self) -> Option<Vec<u8>> {
        let first = *self.packets.keys().next()?;
        let mut seq = match self.next {
            Some(seq) => seq,
            None if self.packets.len() >= 2 => first,
            None => return None,
        };
        if first.saturating_sub(seq) > 2 {
            seq = first;
        }
        self.next = Some(seq + 1);
        self.last = Some(seq);
        // Empty input asks libopus to conceal one missing 20-ms packet.
        Some(self.packets.remove(&seq).unwrap_or_default())
    }
}

fn render(sink: &IAudioRenderClient, pcm: &[i16; SAMPLES]) -> Result<()> {
    unsafe {
        let data = sink.GetBuffer(FRAMES as u32)?;
        ptr::copy_nonoverlapping(pcm.as_ptr(), data.cast::<i16>(), SAMPLES);
        sink.ReleaseBuffer(FRAMES as u32, 0)?;
    }
    Ok(())
}

pub async fn playback(session: &Session) -> Result<()> {
    let device = Device::open(false)?;
    let sink: IAudioRenderClient = unsafe { device.client.GetService()? };
    let capacity = unsafe { device.client.GetBufferSize()? };
    ensure!(
        capacity >= FRAMES as u32,
        "audio device buffer is too small"
    );
    let mut codec = Decoder::new(RATE, Channels::Stereo)?;
    let mut jitter = Jitter::default();
    let mut tick = audio_tick();
    let mut pcm = [0i16; SAMPLES];
    unsafe {
        device.client.Start()?;
    }
    loop {
        tokio::select! {
            packet = session.connection.read_datagram() => jitter.insert(&packet?),
            _ = tick.tick() => {
                let queued = unsafe { device.client.GetCurrentPadding()? };
                if capacity.saturating_sub(queued) >= FRAMES as u32 && queued < FRAMES as u32 {
                    if let Some(packet) = jitter.frame() {
                        if codec.decode(&packet, &mut pcm, false)? == FRAMES {
                            render(&sink, &pcm)?;
                        }
                    } else if queued == 0 {
                        jitter.next = None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loomdesk_core::{Identity, Listener, view_desktop};

    // A quiet, known stereo tone. Hold only a small rolling buffer in memory.
    fn probe_tone() -> [i16; SAMPLES] {
        std::array::from_fn(|i| {
            ((i / 2) as f32 * std::f32::consts::TAU / 48.)
                .sin()
                .mul_add(350., 0.) as i16
        })
    }
    fn contains_tone(pcm: &[i16]) -> bool {
        let mut re = 0.;
        let mut im = 0.;
        for (i, &x) in pcm.iter().step_by(2).enumerate() {
            let phase = i as f32 * std::f32::consts::TAU / 48.;
            re += phase.cos() * f32::from(x);
            im += phase.sin() * f32::from(x);
        }
        re.hypot(im) * 4. / pcm.len().max(1) as f32 > 18.
    }

    #[tokio::test]
    #[ignore = "plays a short, quiet test tone on the default Windows output"]
    async fn windows_audio_round_trip() -> Result<()> {
        let host = Identity::generate()?;
        let viewer = Identity::generate()?;
        let listener = Listener::bind_desktop(&host, viewer.card(), "127.0.0.1:0".parse()?, None)?;
        let invite = listener.invitation().clone();
        let (host, viewer) = tokio::try_join!(
            async { listener.desktop_request().await?.approve(true).await },
            view_desktop(&viewer, host.card(), &invite)
        )?;
        // First pass: Windows output -> loopback capture -> real QUIC datagrams.
        let tone = probe_tone();
        let source = Device::open(false)?;
        let sink: IAudioRenderClient = unsafe { source.client.GetService()? };
        unsafe {
            source.client.Start()?;
        }
        let produce = async {
            let mut clock = audio_tick();
            loop {
                clock.tick().await;
                if unsafe { source.client.GetCurrentPadding()? } < FRAMES as u32 {
                    render(&sink, &tone)?;
                }
            }
        };
        let observe = async {
            let mut decoder = Decoder::new(RATE, Channels::Stereo)?;
            let mut pcm = [0; SAMPLES];
            loop {
                let p = viewer.connection.read_datagram().await?;
                if decoder.decode(&p[8..], &mut pcm, false)? == FRAMES && contains_tone(&pcm) {
                    return Ok::<_, anyhow::Error>(());
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(4), async {
            tokio::select! {r=transmit(&host)=>r,r=produce=>r,r=observe=>r}
        })
        .await
        .context("system loopback capture did not deliver the probe over QUIC")??;
        drop(sink);
        drop(source);
        tokio::time::sleep(Duration::from_millis(150)).await;
        // Second pass: network Opus -> viewer jitter buffer -> WASAPI output.
        let capture = Device::open(true)?;
        let check: IAudioCaptureClient = unsafe { capture.client.GetService()? };
        unsafe {
            capture.client.Start()?;
        }
        let send = async {
            let mut codec = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
            let mut clock = interval(Duration::from_millis(20));
            let mut seq = 10000u64;
            let mut samples = VecDeque::new();
            loop {
                clock.tick().await;
                read_capture(&check, &mut samples)?;
                while samples.len() >= SAMPLES {
                    if contains_tone(&samples.drain(..SAMPLES).collect::<Vec<_>>()) {
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                let mut packet = seq.to_be_bytes().to_vec();
                packet.extend(codec.encode_vec(&tone, MAX_PACKET - 8)?);
                host.connection.send_datagram(packet.into())?;
                seq += 1;
            }
        };
        tokio::time::timeout(Duration::from_secs(4), async {
            tokio::select! {r=playback(&viewer)=>r,r=send=>r}
        })
        .await
        .context("viewer playback did not render the remote tone")??;
        Ok(())
    }
    #[test]
    fn stereo_opus_reorders_and_conceals_one_missing_packet() -> Result<()> {
        let mut enc = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
        let mut dec = Decoder::new(RATE, Channels::Stereo)?;
        let tone = std::array::from_fn::<_, SAMPLES, _>(|i| {
            ((i / 2) as f32 * 0.0576).sin().mul_add(5000., 0.) as i16
        });
        let encoded = enc.encode_vec(&tone, MAX_PACKET - 8)?;
        let packet = |n: u64| [n.to_be_bytes().as_slice(), &encoded].concat();
        let mut queue = Jitter::default();
        for n in [2, 1, 4] {
            queue.insert(&packet(n));
        }
        let mut pcm = [0; SAMPLES];
        for n in 1..=4 {
            let bytes = queue.frame().unwrap();
            assert_eq!(bytes.is_empty(), n == 3);
            assert_eq!(dec.decode(&bytes, &mut pcm, false)?, FRAMES);
        }
        assert!(pcm.iter().any(|v| v.unsigned_abs() > 500));
        queue.insert(&packet(2));
        assert!(queue.frame().is_none());
        Ok(())
    }
}
