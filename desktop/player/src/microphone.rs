//! Opt-in controller microphone. CPAL only mixes and resamples into a bounded
//! queue; device management, Opus and delivery all run off the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use airhand_proto::media::{self, AUDIO_FRAME_MS, AUDIO_SAMPLE_RATE, AudioHeader};
use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

const SAMPLES: usize = (AUDIO_SAMPLE_RATE * AUDIO_FRAME_MS / 1000) as usize;
const FRAME_US: u64 = AUDIO_FRAME_MS as u64 * 1000;
const LIMIT: usize = 6;
const MAX_AGE_US: u64 = LIMIT as u64 * FRAME_US;

// The host deduplicates by capture time even across stop/start in one session.
fn now_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

pub struct Microphone {
    shared: Arc<Shared>,
    worker: thread::ThreadId,
}

struct Shared {
    stopped: AtomicBool,
    callback: Mutex<()>,
    error: OnceLock<cpal::StreamError>,
    tx: mpsc::SyncSender<Option<Block>>,
}

impl Shared {
    fn new() -> (Arc<Self>, mpsc::Receiver<Option<Block>>) {
        let (tx, rx) = mpsc::sync_channel(LIMIT);
        let shared = Self {
            stopped: AtomicBool::new(false),
            callback: Mutex::new(()),
            error: OnceLock::new(),
            tx,
        };
        (Arc::new(shared), rx)
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn deliver(&self, f: impl FnOnce()) {
        let _guard = self.callback.lock().unwrap();
        if !self.stopped() {
            f();
        }
    }

    fn wake(&self) {
        // If the queue is full the worker is already guaranteed to wake.
        let _ = self.tx.try_send(None);
    }
}

impl Microphone {
    /// Call only when the user enables forwarding. `send` gets one unframed
    /// AudioHeader + Opus packet. Both callbacks should return promptly.
    /// Device startup and runtime errors go to `failed`, not the caller.
    pub fn start(
        send: impl Fn(Vec<u8>) + Send + Sync + 'static,
        failed: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Self> {
        let (shared, rx) = Shared::new();
        let state = shared.clone();
        let worker = thread::Builder::new()
            .name("airhand-microphone".into())
            .spawn(move || {
                if let Err(error) = capture(&state, rx, send) {
                    state.deliver(|| failed(format!("{error:#}")));
                }
            })
            .context("starting microphone thread")?;
        Ok(Self {
            shared,
            worker: worker.thread().id(),
        })
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.wake();
        // Fence an in-flight send, never device open/close or encoding. A
        // callback may itself release the handle, in which case it owns the lock.
        if thread::current().id() != self.worker {
            drop(self.shared.callback.lock());
        }
    }
}

fn capture(
    state: &Arc<Shared>,
    rx: mpsc::Receiver<Option<Block>>,
    send: impl Fn(Vec<u8>),
) -> Result<()> {
    if state.stopped() {
        return Ok(());
    }
    let mut encoder = Encoder::new().context("creating microphone encoder")?;
    let device = cpal::default_host()
        .default_input_device()
        .context("no default microphone")?;
    let supported = device.default_input_config().context("microphone format")?;
    let config = supported.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 > 0,
        "invalid microphone format"
    );
    let build = match supported.sample_format() {
        SampleFormat::F32 => stream::<f32>,
        SampleFormat::F64 => stream::<f64>,
        SampleFormat::I8 => stream::<i8>,
        SampleFormat::I16 => stream::<i16>,
        SampleFormat::I24 => stream::<cpal::I24>,
        SampleFormat::I32 => stream::<i32>,
        SampleFormat::I64 => stream::<i64>,
        SampleFormat::U8 => stream::<u8>,
        SampleFormat::U16 => stream::<u16>,
        SampleFormat::U32 => stream::<u32>,
        SampleFormat::U64 => stream::<u64>,
        other => bail!("unsupported microphone format: {other}"),
    };
    if state.stopped() {
        return Ok(());
    }
    let stream = build(&device, &config, state.clone()).context("opening microphone")?;
    if state.stopped() {
        return Ok(());
    }
    stream.play().context("starting microphone")?;
    while !state.stopped() {
        let block = rx
            .recv_timeout(Duration::from_secs(5))
            .context("microphone stopped providing samples")?;
        if let Some(error) = state.error.get() {
            bail!("microphone input stopped: {error}");
        }
        let Some(block) = block else { break };
        if state.stopped() || now_us().saturating_sub(block.end_us) > MAX_AGE_US {
            continue;
        }
        let packet = encoder.encode(&block).context("encoding microphone")?;
        state.deliver(|| send(packet));
    }
    Ok(())
}

fn stream<T: SizedSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    state: Arc<Shared>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let mut input = Input::new(config.sample_rate.0, config.channels.into());
    let data = state.clone();
    device.build_input_stream(
        config,
        move |samples: &[T], _| {
            if !data.stopped() {
                input.push(samples, now_us(), |block| {
                    let _ = data.tx.try_send(Some(block));
                });
            }
        },
        move |error| {
            // Keep the first error even if PCM currently fills the queue.
            let _ = state.error.set(error);
            state.wake();
        },
        None,
    )
}

struct Block {
    samples: [f32; SAMPLES],
    end_us: u64,
}

struct Input {
    rate: u64,
    channels: usize,
    phase: u64,
    previous: Option<f32>,
    samples: [f32; SAMPLES],
    used: usize,
    last_us: u64,
}

impl Input {
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            rate: rate.into(),
            channels,
            phase: 0,
            previous: None,
            samples: [0.0; SAMPLES],
            used: 0,
            last_us: now_us(),
        }
    }

    fn push<T: SizedSample>(&mut self, data: &[T], now: u64, mut emit: impl FnMut(Block))
    where
        f32: FromSample<T>,
    {
        let frames = data.chunks_exact(self.channels);
        let count = frames.len();
        // Don't splice samples left over before a device suspension into a
        // fresh packet on resume.
        if now.saturating_sub(self.last_us) > MAX_AGE_US {
            self.previous = None;
            self.phase = 0;
            self.used = 0;
        }
        for (i, frame) in frames.enumerate() {
            let mono =
                frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / self.channels as f32;
            let mono = if mono.is_finite() {
                mono.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let prev = self.previous.replace(mono).unwrap_or(mono);
            // Integer phase preserves the exact rate across uneven callbacks.
            self.phase += AUDIO_SAMPLE_RATE as u64;
            while self.phase >= self.rate {
                self.phase -= self.rate;
                let t = self.phase as f32 / AUDIO_SAMPLE_RATE as f32;
                self.samples[self.used] = mono + (prev - mono) * t;
                self.used += 1;
                if self.used == SAMPLES {
                    self.used = 0;
                    // A callback can contain several packets. Backdate each
                    // by the remaining input without rewinding on jitter.
                    let tail_us = (count - i - 1) as u64 * 1_000_000 / self.rate;
                    emit(Block {
                        samples: self.samples,
                        end_us: now.saturating_sub(tail_us).max(self.last_us),
                    });
                }
            }
        }
        self.last_us = now;
    }
}

struct Encoder {
    opus: opus::Encoder,
    lookahead_us: u64,
    last_us: Option<u64>,
    seq: u32,
}

impl Encoder {
    fn new() -> Result<Self> {
        let mut opus = opus::Encoder::new(
            AUDIO_SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )?;
        opus.set_bitrate(opus::Bitrate::Bits(32_000))?;
        Ok(Self {
            lookahead_us: opus.get_lookahead()? as u64 * 1_000_000 / AUDIO_SAMPLE_RATE as u64,
            opus,
            last_us: None,
            seq: 0,
        })
    }

    fn encode(&mut self, block: &Block) -> Result<Vec<u8>> {
        let gap = self
            .last_us
            .is_some_and(|last| block.end_us.saturating_sub(last) > MAX_AGE_US);
        if gap {
            self.opus.reset_state()?;
        }
        let mut packet = vec![0; media::MAX_AUDIO_PACKET];
        let len = self
            .opus
            .encode_float(&block.samples, &mut packet[media::HEADER_LEN..])?;
        packet.truncate(media::HEADER_LEN + len);
        self.seq = self.seq.wrapping_add(1);
        let header = AudioHeader {
            seq: self.seq,
            start: self.last_us.is_none() || gap,
            capture_us: block.end_us.saturating_sub(FRAME_US + self.lookahead_us),
        };
        packet[..media::HEADER_LEN].copy_from_slice(&header.encode());
        self.last_us = Some(block.end_us);
        Ok(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_integer_input_resamples_exactly_across_uneven_callbacks() {
        for rate in [8_000, 44_100, 48_000, 96_000] {
            let mut input = Input::new(rate, 2);
            let start = input.last_us;
            let frames = (rate * AUDIO_FRAME_MS * 3 / 1000) as usize;
            let pcm = vec![[24576i16, -8192]; frames];
            let mut blocks = Vec::new();
            let mut n = 0;
            for chunk in pcm.chunks(127) {
                n += chunk.len() as u64;
                let now = start + n * 1_000_000 / rate as u64;
                input.push(chunk.as_flattened(), now, |block| blocks.push(block));
            }
            assert_eq!(blocks.len(), 3);
            assert_eq!(blocks[2].end_us, start + 3 * FRAME_US);
            assert_eq!(input.used, 0);
            for block in blocks {
                assert_eq!(block.samples, [0.25; SAMPLES]);
            }
        }
    }

    #[test]
    fn fractional_phase_interpolates_and_resume_discards_old_pcm() {
        let mut input = Input::new(24_000, 1);
        let now = input.last_us;
        input.push(&[0.0f32], now, |_| unreachable!());
        input.push(&[1.0f32], now + 42, |_| unreachable!());
        assert_eq!(&input.samples[..4], &[0.0, 0.0, 0.5, 1.0]);
        let later = now + 2 * MAX_AGE_US;
        input.push(&[0.0f32; SAMPLES / 2], later, |block| {
            assert_eq!(block.samples, [0.0; SAMPLES]);
        });
        assert_eq!(input.used, 0);
    }

    #[test]
    fn packets_are_single_mono_opus_frames_with_ordered_headers() {
        let mut input = Input::new(AUDIO_SAMPLE_RATE, 1);
        let now = input.last_us + 1_000_000;
        let pcm: Vec<_> = (0..2 * SAMPLES)
            .map(|i| (i as f32 * 0.06).sin() * 0.5)
            .collect();
        let mut blocks = Vec::new();
        input.push(&pcm, now, |block| blocks.push(block));
        input.push(&[0.0f32; SAMPLES], now + 2 * MAX_AGE_US, |block| {
            blocks.push(block)
        });
        assert_eq!(blocks.len(), 3);
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = opus::Decoder::new(AUDIO_SAMPLE_RATE, opus::Channels::Mono).unwrap();
        for (i, block) in blocks.iter().enumerate() {
            let packet = encoder.encode(block).unwrap();
            assert!(packet.len() <= media::MAX_AUDIO_PACKET);
            let header = AudioHeader::decode(&packet).unwrap();
            assert_eq!(header.seq, i as u32 + 1);
            assert_eq!(header.start, i != 1);
            let end = [now - FRAME_US, now, now + 2 * MAX_AGE_US][i];
            assert_eq!(header.capture_us, end - FRAME_US - encoder.lookahead_us);
            let data = media::payload(&packet).unwrap();
            assert_eq!(
                opus::packet::get_nb_channels(data).unwrap(),
                opus::Channels::Mono
            );
            let mut decoded = [0.0; SAMPLES];
            assert_eq!(
                decoder.decode_float(data, &mut decoded, false).unwrap(),
                SAMPLES
            );
            if i < 2 {
                assert!(decoded.iter().any(|v| v.abs() > 0.01));
            }
        }
    }

    #[test]
    fn drop_wakes_worker_and_fences_delivery_without_joining() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<Microphone>();
        let (shared, rx) = Shared::new();
        let state = shared.clone();
        let (started, waiting) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let (release, teardown) = mpsc::channel();
        let worker = thread::spawn(move || {
            state.deliver(|| {
                started.send(()).unwrap();
                assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap().is_none());
                finished.send(()).unwrap();
            });
            teardown.recv_timeout(Duration::from_secs(2)).unwrap();
            state.deliver(|| panic!("sent after drop"));
        });
        let microphone = Microphone {
            shared,
            worker: worker.thread().id(),
        };
        waiting.recv().unwrap();
        drop(microphone);
        done.try_recv().unwrap();
        release.send(()).unwrap();
        worker.join().unwrap();
    }
}
