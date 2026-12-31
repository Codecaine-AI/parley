use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use flume::Receiver;

const SAMPLE_RATE: u32 = 16_000;

#[derive(Clone, Debug)]
pub struct RecordedAudio {
    pub sample_count: usize,
    pub duration_ms: u64,
    pub wav_bytes: Vec<u8>,
    /// How long after the capture clock started the first sample was heard: the microphone
    /// opens on its own thread, some hundred ms after the recording begins. Sample `n` was
    /// heard at `offset_ms + n / 16` ms on the capture clock.
    pub offset_ms: u64,
}

impl RecordedAudio {
    pub(crate) fn from_samples(samples: &[f32], offset_ms: u64) -> Result<Self> {
        Ok(Self {
            sample_count: samples.len(),
            duration_ms: samples.len() as u64 * 1_000 / SAMPLE_RATE as u64,
            wav_bytes: encode_wav_16k(samples)?,
            offset_ms,
        })
    }

    /// Takes a paused recording's pauses out of the audio (`crate::pause`), sample for sample.
    /// `cuts` are on the capture clock; the samples are counted from the first one heard,
    /// `offset_ms` later, so the pauses are moved onto that clock first, as a movie's are.
    pub fn cut(self, cuts: &crate::pause::Cuts) -> Result<Self> {
        if cuts.is_empty() {
            return Ok(self);
        }
        let samples = cuts
            .on_clock_from(self.offset_ms)
            .cut_samples(&decode_wav_16k(&self.wav_bytes)?, u64::from(SAMPLE_RATE));
        Ok(Self {
            sample_count: samples.len(),
            duration_ms: samples.len() as u64 * 1_000 / u64::from(SAMPLE_RATE),
            wav_bytes: encode_wav_16k(&samples)?,
            offset_ms: cuts.shift(self.offset_ms),
        })
    }
}

/// First 16 kHz sample at or after a boundary. Use the same index in the live feed
/// and in the final timeline, even when a callback spans both Pause and Resume.
pub(crate) fn sample_index(first: Instant, at: Instant) -> usize {
    at.saturating_duration_since(first)
        .as_nanos()
        .div_ceil(62_500) as usize
}

#[derive(Default)]
struct InputClock {
    verified: OnceLock<Option<Instant>>,
    first: OnceLock<Instant>,
    muted: Mutex<std::collections::VecDeque<(Instant, Option<Instant>)>>,
}

impl InputClock {
    /// Cache the first check across a failed play and a retry on the default device.
    fn can_start(&self, ready: Option<&Receiver<Instant>>, stop: &Receiver<()>) -> bool {
        self.verified.get_or_init(|| {
            flume::Selector::new()
                .recv(ready?, |stamp| stamp.ok())
                .recv(stop, |_| None)
                .wait()
        });
        !stop.is_disconnected()
    }

    fn set_muted(&self, at: Instant, muted: bool) {
        let mut gaps = self
            .muted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match gaps.back_mut() {
            Some((_, end)) if end.is_none() => {
                if !muted {
                    *end = Some(at);
                }
            }
            _ if muted => gaps.push_back((at, None)),
            _ => {}
        }
    }

    /// Silence the paused portion before publishing it to the waveform or Apple preview.
    fn silence(&self, from: usize, samples: &mut [f32]) {
        let Some(&first) = self.first.get() else {
            return;
        };
        let mut gaps = self
            .muted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(&(start, end)) = gaps.front() {
            let lo = sample_index(first, start)
                .saturating_sub(from)
                .min(samples.len());
            let hi = end
                .map_or(usize::MAX, |t| sample_index(first, t))
                .saturating_sub(from);
            let limit = hi.min(samples.len());
            samples[lo.min(limit)..limit].fill(0.);
            if hi > samples.len() {
                break;
            }
            gaps.pop_front();
        }
    }
}

pub struct AudioRecorder {
    worker: Option<std::thread::JoinHandle<Result<()>>>,
    stop_sender: Option<flume::Sender<()>>,
    samples: Arc<Mutex<Vec<f32>>>,
    /// When the capture clock started, and when the first sample was heard on it.
    clock_started: Instant,
    heard_at: Arc<InputClock>,
    error: Arc<Mutex<Option<String>>>,
    /// A live transcription only for showing the words (`liveWords`), dropped at stop.
    preview: Option<crate::live_transcribe::Live>,
    /// The capsule's view of this recording (`live_audio::begin`).
    shown: Option<u64>,
}

impl AudioRecorder {
    /// `clock_started`: when the capture clock began (`SharedCaptureTelemetry::started_at`),
    /// which is before the microphone opens.
    pub fn start(clock_started: Instant) -> Result<Self> {
        Self::open(true, clock_started, None)
    }

    /// The microphone only for the capsule's waveform and words, while something else records the
    /// narration (the iPhone mirror records it into its movie). `None` when live audio is off.
    pub fn listen() -> Option<Self> {
        if !crate::live_audio::wanted() {
            return None;
        }
        Self::open(false, Instant::now(), None)
            .inspect_err(|error| crate::capture::parley_log(format!("Live audio: {error:#}")))
            .ok()
    }

    pub(crate) fn set_muted(&self, at: Instant, muted: bool) {
        self.heard_at.set_muted(at, muted);
    }

    pub(crate) fn heard_samples(&self) -> bool {
        self.heard_at.first.get().is_some()
    }

    /// `recording`: this is the capture's own audio (its start is timed as `audio_ready_ms`).
    pub(crate) fn open(
        recording: bool,
        clock_started: Instant,
        ready: Option<Receiver<Instant>>,
    ) -> Result<Self> {
        let started = std::time::Instant::now();
        let samples = Arc::new(Mutex::new(Vec::new()));
        let heard_at = Arc::new(InputClock::default());
        let error = Arc::new(Mutex::new(None));
        let (stop_sender, stop_receiver) = flume::unbounded();
        let worker_samples = Arc::clone(&samples);
        let worker_heard_at = Arc::clone(&heard_at);
        let worker_error = Arc::clone(&error);
        let worker = std::thread::Builder::new()
            .name("parley-audio".into())
            .spawn(move || {
                let stream = Self::open_stream(
                    worker_samples,
                    worker_heard_at,
                    worker_error,
                    ready,
                    &stop_receiver,
                )
                .inspect_err(|error| {
                    crate::capture::parley_log(format!("Microphone startup failed: {error:#}"));
                })?;
                if recording {
                    crate::ui::start_metric("audio_ready_ms", started);
                }
                // Stream never crosses threads. Disconnect also stops abandoned recorders.
                let _ = stop_receiver.recv();
                drop(stream);
                Ok(())
            })
            .context("Could not spawn microphone worker")?;
        let show = crate::live_audio::wanted();
        // The Apple Speech stream for the words runs only with `liveWords` on.
        let caption = (show && crate::live_audio::captions_possible())
            .then(|| Arc::new(Mutex::new(crate::live_audio::Caption::default())));
        let preview = caption.clone().and_then(|caption| {
            crate::live_transcribe::Live::preview(Arc::clone(&samples), caption)
                .inspect_err(|error| {
                    crate::capture::parley_log(format!("Live transcription: {error:#}"));
                })
                .ok()
        });
        let shown = show.then(|| crate::live_audio::begin(Arc::clone(&samples), caption));
        Ok(Self {
            worker: Some(worker),
            stop_sender: Some(stop_sender),
            samples,
            clock_started,
            heard_at,
            error,
            preview,
            shown,
        })
    }

    /// The chosen microphone (`mic`), else the macOS default. A chosen device that is missing or
    /// won't open never stops the recording.
    fn open_stream(
        samples: Arc<Mutex<Vec<f32>>>,
        heard_at: Arc<InputClock>,
        error: Arc<Mutex<Option<String>>>,
        ready: Option<Receiver<Instant>>,
        stop: &Receiver<()>,
    ) -> Result<cpal::Stream> {
        let open = |device: &cpal::Device| -> Result<_> {
            let stream = Self::open_device(device, &samples, &heard_at, &error)?;
            if heard_at.can_start(ready.as_ref(), stop) {
                stream.play().context("Could not start microphone")?;
            }
            Ok(stream)
        };
        let choice = crate::mic::choice();
        if let Some(choice) = &choice {
            if let Some(device) = crate::mic::device(&choice.id) {
                let input = crate::mic::Input {
                    id: choice.id.clone(),
                    name: device_name(&device).unwrap_or_else(|| choice.name.clone()),
                };
                crate::mic::note_pick(&crate::mic::Pick::Chosen(&input));
                match open(&device) {
                    Ok(stream) => {
                        crate::capture::parley_log(format!("Microphone: {}", input.name));
                        return Ok(stream);
                    }
                    Err(e) => crate::capture::parley_log(format!(
                        "Microphone: could not open {} ({e:#}); using the default",
                        input.name
                    )),
                }
            } else {
                let default = cpal::default_host()
                    .default_input_device()
                    .and_then(|device| {
                        Some(crate::mic::Input {
                            id: device.id().ok()?.id().to_owned(),
                            name: device_name(&device)?,
                        })
                    });
                let inputs = crate::mic::Inputs {
                    default: default.as_ref().map(|d| d.id.clone()),
                    devices: default.into_iter().collect(),
                };
                crate::mic::note_pick(&crate::mic::Pick::new(Some(choice), &inputs));
            }
        }
        let device = cpal::default_host()
            .default_input_device()
            .context("No microphone is available")?;
        let stream = open(&device)?;
        crate::capture::parley_log(format!(
            "Microphone: {} (default)",
            device_name(&device).unwrap_or_default()
        ));
        Ok(stream)
    }

    fn open_device(
        device: &cpal::Device,
        samples: &Arc<Mutex<Vec<f32>>>,
        heard_at: &Arc<InputClock>,
        error: &Arc<Mutex<Option<String>>>,
    ) -> Result<cpal::Stream> {
        let supported = device.default_input_config()?;
        let config = supported.config();
        crate::capture::parley_log(format!(
            "Microphone: {} Hz, {} ch, {:?}",
            config.sample_rate,
            config.channels,
            supported.sample_format()
        ));
        ensure!(
            config.channels > 0 && config.sample_rate > 0,
            "Invalid microphone format"
        );
        let error = error.clone();
        let on_error = move |err: cpal::Error| {
            // A buffer under- or overrun drops a few samples; the recording goes on.
            if err.kind() == cpal::ErrorKind::Xrun {
                return;
            }
            if let Ok(mut error) = error.lock() {
                *error = Some(err.to_string());
            }
        };
        macro_rules! stream {
            ($ty:ty) => {
                device.build_input_stream::<$ty, _, _>(
                    config,
                    input_callback(config, samples.clone(), heard_at.clone(), Instant::now),
                    on_error,
                    None,
                )?
            };
        }
        Ok(match supported.sample_format() {
            cpal::SampleFormat::F32 => stream!(f32),
            cpal::SampleFormat::F64 => stream!(f64),
            cpal::SampleFormat::I8 => stream!(i8),
            cpal::SampleFormat::I16 => stream!(i16),
            cpal::SampleFormat::I24 => stream!(cpal::I24),
            cpal::SampleFormat::I32 => stream!(i32),
            cpal::SampleFormat::I64 => stream!(i64),
            cpal::SampleFormat::U8 => stream!(u8),
            cpal::SampleFormat::U16 => stream!(u16),
            cpal::SampleFormat::U24 => stream!(cpal::U24),
            cpal::SampleFormat::U32 => stream!(u32),
            cpal::SampleFormat::U64 => stream!(u64),
            format => bail!("Unsupported microphone format: {format}"),
        })
    }

    fn join_worker(&mut self) -> Result<()> {
        self.stop_sender.take();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow!("Microphone worker panicked"))??;
        }
        Ok(())
    }

    pub fn stop(self) -> Result<RecordedAudio> {
        let start = self.clock_started;
        let (samples, first) = self.stop_samples()?;
        RecordedAudio::from_samples(
            &samples,
            first.saturating_duration_since(start).as_millis() as u64,
        )
    }

    /// Join before reading. A final callback may contain samples from either side of a
    /// mode change. Keep the device clock and unquantized samples until they are split.
    pub(crate) fn stop_samples(mut self) -> Result<(Vec<f32>, Instant)> {
        self.stop_showing();
        // Joining drops the stream and stops its callback before taking the buffer,
        // including a stop requested while the device was still being initialized.
        self.join_worker()?;
        let error = self
            .error
            .lock()
            .map_err(|_| anyhow!("Microphone error lock poisoned"))?
            .take();
        let samples_16k = std::mem::take(
            &mut *self
                .samples
                .lock()
                .map_err(|_| anyhow!("Microphone buffer lock poisoned"))?,
        );
        // An overload, or a device unplugged partway, keeps what was heard before it.
        if let Some(error) = error {
            if samples_16k.is_empty() {
                bail!("Microphone capture failed: {error}");
            }
            crate::capture::parley_log(format!("Microphone: {error}; keeping what it heard"));
        }
        Ok((
            samples_16k,
            self.heard_at
                .first
                .get()
                .copied()
                .unwrap_or(self.clock_started),
        ))
    }
}

impl AudioRecorder {
    /// Takes the recording out of the capsule and stops the words' own transcription.
    fn stop_showing(&mut self) {
        if let Some(id) = self.shown.take() {
            crate::live_audio::end(id);
        }
        self.preview.take();
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop_showing();
        let _ = self.join_worker();
    }
}

fn device_name(device: &cpal::Device) -> Option<String> {
    Some(device.description().ok()?.name().to_owned())
}

fn input_callback<T>(
    config: cpal::StreamConfig,
    samples: Arc<Mutex<Vec<f32>>>,
    heard_at: Arc<InputClock>,
    now: impl Fn() -> Instant,
) -> impl FnMut(&[T], &cpal::InputCallbackInfo)
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let mut phase = 0_u32;
    let mut sum = 0.0_f64;
    let mut prefix = None;
    move |mut data, info| {
        if data.is_empty() {
            return;
        }
        if heard_at.first.get().is_none() {
            let Some(&verified) = heard_at.verified.get() else {
                return; // Playback has not been released.
            };
            // Count native frames once from the hardware stamp, even when the prefix
            // spans callbacks. No unverified frame may contribute to a resampled value.
            let (first, skip) = prefix.get_or_insert_with(|| {
                let captured = first_heard(now(), info.timestamp());
                let boundary = verified.unwrap_or(captured);
                let early = boundary.saturating_duration_since(captured);
                let frames = (early.as_nanos() * rate as u128).div_ceil(1_000_000_000);
                let offset = Duration::from_nanos((frames * 1_000_000_000 / rate as u128) as u64);
                (captured + offset, frames as usize * channels)
            });
            if data.len() <= *skip {
                *skip -= data.len();
                return;
            }
            data = &data[*skip..];
            let _ = heard_at.first.set(*first);
        }
        let Ok(mut output) = samples.lock() else {
            return;
        };
        let from = output.len();
        for frame in data.chunks_exact(channels) {
            let mono = frame
                .iter()
                .map(|sample| sample.to_sample::<f32>() as f64)
                .sum::<f64>()
                / channels as f64;
            let mono = if mono.is_finite() { mono } else { 0.0 };
            // Area averaging gives a continuous-phase downmix/decimator,
            // including non-integer ratios such as 44.1 kHz -> 16 kHz.
            let mut remaining = SAMPLE_RATE;
            while remaining > 0 {
                let weight = remaining.min(rate - phase);
                sum += mono * weight as f64;
                phase += weight;
                remaining -= weight;
                if phase == rate {
                    output.push((sum / rate as f64) as f32);
                    phase = 0;
                    sum = 0.0;
                }
            }
        }
        heard_at.silence(from, &mut output[from..]);
    }
}

/// When the first sample of the stream's first buffer was heard. The buffer reached the
/// callback at `delivered`; the stream's own clock says how long before that its first sample
/// was captured (`stamp.capture`), which is the buffer's length and the device's latency (on
/// macOS: the I/O buffer, the device latency and its safety offset).
fn first_heard(delivered: Instant, stamp: cpal::InputStreamTimestamp) -> Instant {
    let since_capture = stamp.callback.saturating_duration_since(stamp.capture);
    delivered.checked_sub(since_capture).unwrap_or(delivered)
}

/// Reads a 16 kHz mono WAV (as written by `parley-helper audio`) back into a recording.
pub fn recorded_audio_from_wav(wav_bytes: Vec<u8>) -> Result<RecordedAudio> {
    let sample_count = wav_16k_reader(&wav_bytes)?.duration() as usize;
    Ok(RecordedAudio {
        sample_count,
        duration_ms: sample_count as u64 * 1_000 / u64::from(SAMPLE_RATE),
        wav_bytes,
        offset_ms: 0,
    })
}

/// Decodes a 16 kHz mono 16-bit WAV (this module's own format) into samples.
pub fn decode_wav_16k(wav_bytes: &[u8]) -> Result<Vec<f32>> {
    wav_16k_reader(wav_bytes)?
        .into_samples::<i16>()
        .map(|sample| Ok(f32::from(sample?) / 32_768.0))
        .collect()
}

/// Decodes a 16 kHz mono 16-bit WAV into its raw samples.
#[cfg(test)]
pub fn decode_wav_pcm16(wav_bytes: &[u8]) -> Result<Vec<i16>> {
    Ok(wav_16k_reader(wav_bytes)?
        .into_samples::<i16>()
        .collect::<Result<_, _>>()?)
}

fn wav_16k_reader(wav_bytes: &[u8]) -> Result<hound::WavReader<Cursor<&[u8]>>> {
    let reader = hound::WavReader::new(Cursor::new(wav_bytes))?;
    let spec = reader.spec();
    ensure!(
        spec.sample_rate == SAMPLE_RATE
            && spec.channels == 1
            && spec.bits_per_sample == 16
            && spec.sample_format == hound::SampleFormat::Int,
        "Expected 16 kHz mono 16-bit audio"
    );
    Ok(reader)
}

const ISLAND_WINDOW_MS: u64 = 50;
const ISLAND_MERGE_SILENCE_MS: u64 = 350;

/// Energy-based speech spans in milliseconds, quantized to 50 ms. These are not recognizer
/// timestamps. The speech threshold follows the recording's own noise floor (10th percentile of
/// window energy) so a quiet microphone and a noisy room both find their speech.
pub fn speech_islands(samples_16k: &[f32]) -> Vec<(u64, u64)> {
    let window = (u64::from(SAMPLE_RATE) * ISLAND_WINDOW_MS / 1_000) as usize;
    let rms: Vec<f64> = samples_16k
        .chunks(window)
        .map(|chunk| {
            (chunk
                .iter()
                .map(|&x| {
                    if x.is_finite() {
                        f64::from(x).powi(2)
                    } else {
                        0.0
                    }
                })
                .sum::<f64>()
                / chunk.len() as f64)
                .sqrt()
        })
        .collect();
    if rms.is_empty() {
        return Vec::new();
    }
    let mut sorted = rms.clone();
    sorted.sort_by(f64::total_cmp);
    let floor = sorted[sorted.len() / 10];
    let threshold = (floor * 3.0).clamp(0.005, 0.02);
    let mut islands: Vec<(u64, u64)> = Vec::new();
    for (index, &level) in rms.iter().enumerate() {
        if level <= threshold {
            continue;
        }
        let start = index as u64 * ISLAND_WINDOW_MS;
        let end = start + ISLAND_WINDOW_MS;
        match islands.last_mut() {
            Some(last) if start.saturating_sub(last.1) < ISLAND_MERGE_SILENCE_MS => last.1 = end,
            _ => islands.push((start, end)),
        }
    }
    let duration = samples_16k.len() as u64 * 1_000 / u64::from(SAMPLE_RATE);
    for island in &mut islands {
        island.1 = island.1.min(duration);
    }
    islands.retain(|&(a, b)| b > a);
    islands
}

/// One sample as `audio.wav` stores it.
pub fn pcm16(sample: f32) -> i16 {
    let sample = if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (sample * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

pub fn encode_wav_16k(samples_16k: &[f32]) -> Result<Vec<u8>> {
    let mut bytes = Cursor::new(Vec::with_capacity(44 + samples_16k.len() * 2));
    {
        let mut writer = hound::WavWriter::new(
            &mut bytes,
            hound::WavSpec {
                channels: 1,
                sample_rate: SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        let mut i16_writer = writer.get_i16_writer(samples_16k.len() as u32);
        for &sample in samples_16k {
            i16_writer.write_sample(pcm16(sample));
        }
        i16_writer.flush()?;
        writer.finalize()?;
    }
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// A recording paused from 2 s to 5 s: `audio.wav` is 3 s shorter and the sound at 5 s
    /// follows the sound at 2 s.
    #[test]
    fn a_paused_recordings_audio_loses_the_pauses() {
        // Each sample holds which tenth of a second it was heard in.
        let heard_at = |index: usize| (index / 1_600) as f32 / 100.0;
        let samples: Vec<f32> = (0..8 * 16_000).map(heard_at).collect();
        let audio = recorded_audio_from_wav(encode_wav_16k(&samples).unwrap()).unwrap();
        let cuts = crate::pause::Cuts::new(vec![crate::pause::Span {
            start_ms: 2_000,
            end_ms: 5_000,
        }]);
        let cut = audio.cut(&cuts).unwrap();
        assert_eq!((cut.duration_ms, cut.sample_count), (5_000, 80_000));
        let kept = decode_wav_16k(&cut.wav_bytes).unwrap();
        assert_eq!(kept.len(), 80_000);
        assert!((kept[31_999] - 0.19).abs() < 0.001, "{}", kept[31_999]);
        assert!((kept[32_000] - 0.50).abs() < 0.001, "{}", kept[32_000]);
        assert!((kept[79_999] - 0.79).abs() < 0.001, "{}", kept[79_999]);
    }

    /// A callback's timestamp for a buffer whose first sample was captured `ago`.
    pub(super) fn stamp(ago: Duration) -> cpal::InputStreamTimestamp {
        let callback = cpal::StreamInstant::from_millis(90_000);
        cpal::InputStreamTimestamp {
            callback,
            capture: callback.checked_sub(ago).unwrap(),
        }
    }

    /// Audio heard from 200 ms to 9 s on the capture clock: each sample holds the millisecond
    /// it was heard in.
    fn heard_from_200_ms() -> Vec<f32> {
        (0..8_800 * 16)
            .map(|index| (200 + index / 16) as f32 / 32_768.0)
            .collect()
    }

    /// Takes a pause from 5 s to 7 s on the capture clock out of `audio` (`heard_from_200_ms`)
    /// and checks that no paused sample stays and no other sample is lost.
    fn assert_loses_exactly_the_pause(audio: RecordedAudio) {
        let paused = 5_000..7_000;
        let cuts = crate::pause::Cuts::new(vec![crate::pause::Span {
            start_ms: paused.start as u64,
            end_ms: paused.end as u64,
        }]);
        let cut = audio.cut(&cuts).unwrap();
        let kept: Vec<usize> = decode_wav_pcm16(&cut.wav_bytes)
            .unwrap()
            .into_iter()
            .map(|ms| ms as usize)
            .collect();
        let stayed: Vec<usize> = kept
            .iter()
            .copied()
            .filter(|ms| paused.contains(ms))
            .collect();
        assert!(
            stayed.is_empty(),
            "{} paused samples stayed, heard from {:?} to {:?} ms",
            stayed.len(),
            stayed.first(),
            stayed.last()
        );
        let expected: Vec<usize> = (0..8_800 * 16)
            .map(|index| 200 + index / 16)
            .filter(|ms| !paused.contains(ms))
            .collect();
        assert_eq!(kept.len(), expected.len(), "kept samples were lost");
        assert!(
            kept == expected,
            "the kept samples are not the unpaused ones"
        );
        // It still starts 200 ms into the capture, which is before the pause.
        assert_eq!((cut.duration_ms, cut.offset_ms), (6_800, 200));
    }

    /// The microphone opens a little after the capture clock starts (here 200 ms), and the
    /// pauses are on that clock: a pause from 5 s to 7 s is 4.8 s to 6.8 s into the audio.
    #[test]
    fn audio_that_started_late_loses_exactly_the_paused_samples() {
        assert_loses_exactly_the_pause(RecordedAudio {
            offset_ms: 200,
            ..recorded_audio_from_wav(encode_wav_16k(&heard_from_200_ms()).unwrap()).unwrap()
        });
    }

    /// A buffer reaches the callback after the device's latency as well as its own length:
    /// 480 frames at 48 kHz (10 ms) heard from 200 ms, through a device that is 200 ms latent,
    /// arrive at 410 ms. The recorder times the first sample by the stream's capture stamp, so
    /// the audio starts at 200 ms and a pause comes out of the right samples.
    #[test]
    fn a_latent_microphone_s_first_sample_is_timed_by_its_capture_stamp() {
        let clock_started = Instant::now();
        let delivered = clock_started + Duration::from_millis(410);
        let device = AudioRecorder::synthetic(clock_started);
        let (_cancel, stop) = flume::unbounded();
        assert!(device.heard_at.can_start(None, &stop));
        let mut input = device.input(48_000, 1, 210);
        let data: Vec<_> = heard_from_200_ms()
            .into_iter()
            .flat_map(|s| [s; 3])
            .collect();
        for (n, buffer) in data.chunks_exact(480).enumerate() {
            input(delivered + Duration::from_millis(n as u64 * 10), buffer);
        }
        drop(input);
        let audio = device.stop().unwrap();
        assert_eq!(audio.offset_ms, 200);
        assert_loses_exactly_the_pause(audio);
    }

    #[test]
    fn privacy_paused_dictate_keeps_the_first_screen_buffer_and_retries_safely() {
        use crate::shared::speech::mic::{Finish, Route, Take};
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let device = AudioRecorder::synthetic(start);
        let clock = device.heard_at.clone();
        clock.first.set(start).unwrap();
        let samples = device.samples.clone();
        let mut take = Take::from_device(start, Route::Dictate, device);
        let callback = |until, value| {
            let mut data = samples.lock().unwrap();
            let from = data.len();
            data.resize(until * 16, value);
            clock.silence(from, &mut data[from..]);
        };
        take.change(start, Route::Paused);
        for ms in [100, 300, 500] {
            take.prepare_screen(at(ms));
            callback(ms as usize + 80, 0.25); // while the overlay opens
            if ms != 300 {
                take.add_screen(at(ms));
            }
            // A failed restart keeps the preceding pause open.
            take.change(at(ms + 80), Route::Paused);
            callback(ms as usize + 100, -0.5);
        }
        let parts = take.finish(Finish::Annotation).unwrap();
        assert!(parts.speech.is_empty());
        let pcm = decode_wav_pcm16(&parts.narration().unwrap().wav_bytes).unwrap();
        assert_eq!(pcm.len(), 2 * 1280);
        assert!(pcm.iter().all(|&s| s == pcm16(0.25)));
        eprintln!("Initial start and retry retained 1280/1280 samples each, failed restart retained 0");
    }

    #[test]
    fn privacy_paused_samples_are_muted_before_preview_even_for_a_late_callback() {
        let clock = InputClock::default();
        let start = Instant::now();
        clock.set_muted(start + Duration::from_micros(125), true);
        clock.set_muted(start + Duration::from_micros(250), false);
        clock.set_muted(start + Duration::from_micros(375), true);
        clock.first.set(start).unwrap();
        let mut samples = [1.; 8];
        clock.silence(0, &mut samples[..3]);
        clock.silence(3, &mut samples[3..]);
        assert_eq!(samples, [1., 1., 0., 0., 1., 1., 0., 0.]);
        let mut later = [1.; 8];
        clock.silence(8, &mut later);
        assert_eq!(later, [0.; 8]);
    }

    #[test]
    fn stop_joins_worker_before_reading_its_last_samples() {
        let samples = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&samples);
        let clock_started = Instant::now();
        let (stop_sender, stop_receiver) = flume::unbounded();
        let worker = std::thread::spawn(move || {
            // Model a final callback flushed while the worker drops its stream.
            assert!(matches!(
                stop_receiver.recv_timeout(Duration::from_secs(2)),
                Err(flume::RecvTimeoutError::Disconnected)
            ));
            output.lock().unwrap().extend([0.1, 0.2, 0.3]);
            Ok(())
        });
        let audio = AudioRecorder {
            worker: Some(worker),
            stop_sender: Some(stop_sender),
            samples,
            clock_started,
            heard_at: Arc::new(InputClock { first: OnceLock::from(first_heard(
                clock_started + Duration::from_millis(230),
                stamp(Duration::from_millis(10)),
            )), ..Default::default() }),
            error: Arc::new(Mutex::new(None)),
            preview: None,
            shown: None,
        }
        .stop()
        .unwrap();
        assert_eq!(audio.sample_count, 3);
        // The first buffer arrived 230 ms into the capture, 10 ms after its first sample was
        // captured, so that sample was heard at 220 ms.
        assert_eq!(audio.offset_ms, 220);
        assert_eq!(
            hound::WavReader::new(Cursor::new(audio.wav_bytes))
                .unwrap()
                .duration(),
            3
        );
    }

    #[test]
    fn a_device_lost_partway_keeps_what_it_heard() {
        let recorder = |samples: Vec<f32>| AudioRecorder {
            worker: None,
            stop_sender: None,
            samples: Arc::new(Mutex::new(samples)),
            clock_started: Instant::now(),
            heard_at: Default::default(),
            error: Arc::new(Mutex::new(Some("Device disconnected".into()))),
            preview: None,
            shown: None,
        };
        assert_eq!(recorder(vec![0.1; 160]).stop().unwrap().sample_count, 160);
        assert!(recorder(Vec::new()).stop().is_err());
    }

    #[test]
    fn stop_propagates_background_initialization_failure() {
        let recorder = AudioRecorder {
            worker: Some(std::thread::spawn(|| bail!("device unavailable"))),
            stop_sender: None,
            samples: Arc::new(Mutex::new(Vec::new())),
            clock_started: Instant::now(),
            heard_at: Default::default(),
            error: Arc::new(Mutex::new(None)),
            preview: None,
            shown: None,
        };
        assert!(
            recorder
                .stop()
                .unwrap_err()
                .to_string()
                .contains("device unavailable")
        );
    }

    #[test]
    fn speech_islands_merge_only_short_silences() {
        let mut samples = vec![0.0; 32_000];
        samples[1_600..4_800].fill(0.2); // 100..300
        samples[8_800..12_800].fill(0.2); // 550..800: merge 250 ms gap
        samples[18_400..20_800].fill(0.2); // 1150..1300: keep 350 ms gap
        assert_eq!(speech_islands(&samples), vec![(100, 800), (1_150, 1_300)]);
        assert!(speech_islands(&[0.001; 800]).is_empty());
        assert!(speech_islands(&[]).is_empty());
    }

    #[test]
    fn speech_islands_adapt_to_a_noisy_floor() {
        let mut samples: Vec<f32> = (0..32_000)
            .map(|i| if i % 2 == 0 { 0.006 } else { -0.006 })
            .collect();
        samples[8_000..16_000]
            .iter_mut()
            .for_each(|s| *s = if *s > 0.0 { 0.15 } else { -0.15 });
        assert_eq!(speech_islands(&samples), vec![(500, 1_000)]);
    }

    #[test]
    fn decoded_wav_round_trips() {
        let wav = encode_wav_16k(&[0.0, 0.5, -0.5]).unwrap();
        assert_eq!(decode_wav_16k(&wav).unwrap(), vec![0.0, 0.5, -0.5]);
        assert!(decode_wav_16k(b"nope").is_err());
    }

    #[test]
    fn wav_is_mono_16k_pcm_and_clips_safely() {
        let bytes = encode_wav_16k(&[-2.0, -0.5, 0.0, 0.5, 2.0, f32::NAN]).unwrap();
        let mut reader = hound::WavReader::new(Cursor::new(bytes)).unwrap();
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().bits_per_sample, 16);
        assert_eq!(reader.spec().sample_format, hound::SampleFormat::Int);
        assert_eq!(
            reader
                .samples::<i16>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap(),
            vec![-32_768, -16_384, 0, 16_384, 32_767, 0]
        );
    }
}
