use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, Sample, SampleFormat, SizedSample, StreamConfig, SupportedBufferSize,
    SupportedStreamConfig,
};
use serde::{Deserialize, Serialize};

use crate::editor::exporter::{unique_sibling_temp_path, TempFileGuard};
use crate::error::{AppError, AppResult};

/// Minimum valid duration (seconds) for a saved voiceover take.
pub const MIN_VOICEOVER_DURATION_SECS: f64 = 0.1;

/// Bounded PCM chunk channel capacity (~5s buffer at 48 kHz / 512-frame callbacks).
const PCM_CHANNEL_CAPACITY: usize = 512;

/// Minimum interval between emitted meter level events (~20 Hz).
const METER_INTERVAL: Duration = Duration::from_millis(50);

/// Maximum RIFF/WAVE payload size representable in standard 32-bit RIFF headers.
const MAX_WAV_DATA_BYTES: u64 = (u32::MAX as u64) - 44;

/// Audio input device descriptor returned to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Real-time recording level and sample-accurate elapsed time emitted to the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VoiceoverLevelEvent {
    pub elapsed_secs: f64,
    pub level: f32,
    pub peak: f32,
}

/// Events emitted by an active voiceover recording session.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceoverEvent {
    Level(VoiceoverLevelEvent),
    Error(String),
}

/// Metadata returned when a voiceover recording finalizes cleanly to disk.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceoverRecordingResult {
    pub output_path: PathBuf,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Write a standard 44-byte RIFF/WAVE 16-bit signed little-endian PCM header.
fn encode_wav_header(sample_rate: u32, channels: u16, data_bytes: u32) -> [u8; 44] {
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let riff_chunk_size = 36u32.saturating_add(data_bytes);

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_chunk_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM linear quantization
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    hdr
}

/// Streaming 16-bit PCM mono WAV writer backed by an RAII sibling temp file.
struct WavPcmMonoWriter {
    /// Declared before `guard` so Rust closes the file handle before `TempFileGuard`
    /// removes the sibling temp file on cancel/error/short-take drop (critical on Windows).
    writer: BufWriter<File>,
    guard: TempFileGuard,
    sample_rate: u32,
    written_frames: u64,
}

impl WavPcmMonoWriter {
    fn create(target_path: &Path, sample_rate: u32) -> AppResult<Self> {
        if sample_rate == 0 {
            return Err(AppError::Voiceover(
                "Audio input sample rate must be greater than zero".to_string(),
            ));
        }
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = unique_sibling_temp_path(target_path, "voiceover.wav.tmp")?;
        let guard = TempFileGuard::reserve(tmp_path)?;
        let file = OpenOptions::new().write(true).open(guard.path())?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let placeholder = encode_wav_header(sample_rate, 1, 0);
        writer.write_all(&placeholder)?;
        Ok(Self {
            writer,
            guard,
            sample_rate,
            written_frames: 0,
        })
    }

    fn write_mono_i16(&mut self, samples: &[i16]) -> AppResult<()> {
        if samples.is_empty() {
            return Ok(());
        }
        let next_frames = self
            .written_frames
            .checked_add(samples.len() as u64)
            .ok_or_else(|| AppError::Voiceover("Voiceover recording exceeded size limit".into()))?;
        let next_bytes = next_frames
            .checked_mul(2)
            .ok_or_else(|| AppError::Voiceover("Voiceover recording exceeded size limit".into()))?;
        if next_bytes > MAX_WAV_DATA_BYTES {
            return Err(AppError::Voiceover(
                "Voiceover recording exceeded maximum 4 GiB WAV size limit".to_string(),
            ));
        }

        let mut byte_buf = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            byte_buf.extend_from_slice(&s.to_le_bytes());
        }
        self.writer.write_all(&byte_buf)?;
        self.written_frames = next_frames;
        Ok(())
    }

    fn duration_secs(&self) -> f64 {
        self.written_frames as f64 / f64::from(self.sample_rate)
    }

    fn finalize(mut self, target_path: &Path) -> AppResult<VoiceoverRecordingResult> {
        let duration_secs = self.duration_secs();
        if duration_secs + 1e-9 < MIN_VOICEOVER_DURATION_SECS {
            return Err(AppError::Voiceover(format!(
                "Voiceover recording is too short ({:.2}s; minimum {:.1}s)",
                duration_secs, MIN_VOICEOVER_DURATION_SECS
            )));
        }

        self.writer.flush()?;
        let mut file = self
            .writer
            .into_inner()
            .map_err(|e| AppError::Voiceover(format!("Failed to flush WAV buffer: {}", e)))?;
        let data_bytes = u32::try_from(self.written_frames * 2)
            .map_err(|_| AppError::Voiceover("WAV data length overflow".to_string()))?;
        let header = encode_wav_header(self.sample_rate, 1, data_bytes);
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.sync_all()?;
        drop(file);

        std::fs::rename(self.guard.path(), target_path).map_err(|e| {
            AppError::Voiceover(format!(
                "Failed to save voiceover file '{}': {}",
                target_path.display(),
                e
            ))
        })?;
        self.guard.disarm();

        Ok(VoiceoverRecordingResult {
            output_path: target_path.to_path_buf(),
            duration_secs,
            sample_rate: self.sample_rate,
            channels: 1,
        })
    }
}

/// Convert any CPAL PCM sample type to normalized `f32` in `[-1.0, 1.0]`.
trait PcmSampleToF32: Sample {
    fn to_normalized_f32(self) -> f32;
}

macro_rules! impl_pcm_sample_to_f32_via_dasp {
    ($($t:ty),+ $(,)?) => {
        $(
            impl PcmSampleToF32 for $t {
                #[inline]
                fn to_normalized_f32(self) -> f32 {
                    f32::from_sample(self)
                }
            }
        )+
    };
}

impl_pcm_sample_to_f32_via_dasp!(f32, f64, i8, i16, i32, i64, u8, u16, cpal::U24, u32, u64);

impl PcmSampleToF32 for cpal::I24 {
    #[inline]
    fn to_normalized_f32(self) -> f32 {
        // Sign-extend from bit 23 so un-sign-extended 24-in-32 ALSA/PulseAudio
        // passthrough (upper byte 0x00 on negative samples) decodes accurately
        // instead of clipping to +1.0.
        let signed = (self.inner() << 8) >> 8;
        (signed as f32) / 8_388_608.0
    }
}

/// Non-blocking PCM sink passed to capture backends.
///
/// Audio callbacks must never block or perform disk I/O. Frames are downmixed
/// to mono `i16` and submitted via `SyncSender::try_send`; queue overflow or
/// writer disconnection records a fatal error and emits `VoiceoverEvent::Error`
/// rather than silently dropping audio frames.
#[derive(Clone)]
pub struct VoiceoverPcmSink {
    tx: SyncSender<Vec<i16>>,
    channels: usize,
    aborted: Arc<AtomicBool>,
    cancel_writer: Arc<AtomicBool>,
    fatal_error: Arc<Mutex<Option<String>>>,
    event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
}

impl VoiceoverPcmSink {
    fn new(
        tx: SyncSender<Vec<i16>>,
        channels: usize,
        aborted: Arc<AtomicBool>,
        cancel_writer: Arc<AtomicBool>,
        fatal_error: Arc<Mutex<Option<String>>>,
        event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
    ) -> Self {
        Self {
            tx,
            channels: channels.max(1),
            aborted,
            cancel_writer,
            fatal_error,
            event_tx,
        }
    }

    /// Downmix interleaved samples of any CPAL PCM sample type directly to mono `i16`
    /// without an intermediate `Vec<f32>` allocation on the audio callback thread.
    fn push_interleaved_samples<T>(&self, interleaved: &[T])
    where
        T: PcmSampleToF32,
    {
        if interleaved.is_empty()
            || self.aborted.load(Ordering::Acquire)
            || self.cancel_writer.load(Ordering::Acquire)
        {
            return;
        }
        let ch = self.channels;
        let frame_count = interleaved.len() / ch;
        if frame_count == 0 {
            return;
        }
        let mut mono = Vec::with_capacity(frame_count);
        let inv_ch = 1.0_f32 / (ch as f32);
        for frame in interleaved.chunks_exact(ch) {
            let mut sum = 0.0_f32;
            for &raw in frame {
                let s = raw.to_normalized_f32();
                sum += if s.is_finite() { s } else { 0.0 };
            }
            let avg = (sum * inv_ch).clamp(-1.0, 1.0);
            let quantized = if avg >= 1.0 {
                i16::MAX
            } else if avg <= -1.0 {
                i16::MIN
            } else {
                (avg * f32::from(i16::MAX)).round() as i16
            };
            mono.push(quantized);
        }
        self.push_mono_i16(mono);
    }

    /// Downmix interleaved `f32` samples (`[-1.0, 1.0]`) to mono `i16` and enqueue non-blockingly.
    pub fn push_interleaved_f32(&self, interleaved: &[f32]) {
        self.push_interleaved_samples(interleaved);
    }

    /// Submit pre-mixed mono `i16` samples non-blockingly.
    pub fn push_mono_i16(&self, mono: Vec<i16>) {
        if mono.is_empty()
            || self.aborted.load(Ordering::Acquire)
            || self.cancel_writer.load(Ordering::Acquire)
        {
            return;
        }
        match self.tx.try_send(mono) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.report_error(
                    "Audio capture buffer overflowed while writing voiceover; recording aborted to preserve sync"
                        .to_string(),
                );
            }
            Err(TrySendError::Disconnected(_)) => {
                if self.cancel_writer.load(Ordering::Acquire)
                    || self.aborted.load(Ordering::Acquire)
                {
                    return;
                }
                // Non-blocking check so the real-time audio callback never blocks on the mutex.
                let already_recorded = match self.fatal_error.try_lock() {
                    Ok(guard) => guard.is_some(),
                    Err(_) => true,
                };
                if !already_recorded {
                    self.report_error(
                        "Audio writer stopped unexpectedly while recording voiceover".to_string(),
                    );
                }
            }
        }
    }

    /// Record a fatal capture error and notify the frontend once without blocking
    /// the real-time audio callback thread.
    ///
    /// Publishes `fatal_error` before setting `aborted = true` so the writer thread
    /// never observes `aborted == true` while `fatal_error` is still `None`.
    pub fn report_error(&self, message: String) {
        if self.cancel_writer.load(Ordering::Acquire) || self.aborted.load(Ordering::Acquire) {
            return;
        }
        let recorded = match self.fatal_error.try_lock() {
            Ok(mut guard) => {
                if guard.is_none() {
                    *guard = Some(message.clone());
                    true
                } else {
                    false
                }
            }
            Err(_) => false,
        };
        self.aborted.store(true, Ordering::Release);
        if recorded {
            let _ = self.event_tx.try_send(VoiceoverEvent::Error(message));
        }
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }
}

/// Running RMS/peak accumulator shared by chunk arrival and timeout meter flushes.
#[derive(Default)]
struct MeterAccumulator {
    acc_sq: f64,
    acc_count: u64,
    acc_peak: f32,
}

impl MeterAccumulator {
    fn push_samples(&mut self, samples: &[i16]) {
        for &s in samples {
            let norm = (f32::from(s) / f32::from(i16::MAX)).abs().min(1.0);
            self.acc_sq += f64::from(norm) * f64::from(norm);
            self.acc_count += 1;
            if norm > self.acc_peak {
                self.acc_peak = norm;
            }
        }
    }

    fn take_level(&mut self, elapsed_secs: f64) -> VoiceoverLevelEvent {
        let level = if self.acc_count > 0 {
            (self.acc_sq / self.acc_count as f64).sqrt().min(1.0) as f32
        } else {
            0.0
        };
        let peak = self.acc_peak;
        self.acc_sq = 0.0;
        self.acc_count = 0;
        self.acc_peak = 0.0;
        VoiceoverLevelEvent {
            elapsed_secs,
            level,
            peak,
        }
    }
}

/// Active capture stream returned by an [`AudioCaptureBackend`].
pub struct ActiveCaptureStream {
    pub device_name: String,
    pub sample_rate: u32,
    stop_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl ActiveCaptureStream {
    pub fn new<F>(device_name: String, sample_rate: u32, stop_fn: F) -> Self
    where
        F: FnOnce() + Send + 'static,
    {
        Self {
            device_name,
            sample_rate,
            stop_fn: Some(Box::new(stop_fn)),
        }
    }

    fn stop(&mut self) {
        if let Some(stop_fn) = self.stop_fn.take() {
            stop_fn();
        }
    }
}

impl Drop for ActiveCaptureStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Factory invoked by an [`AudioCaptureBackend`] once device sample rate & channel count are known.
pub type SinkFactory = Box<dyn FnOnce(u32, usize) -> AppResult<VoiceoverPcmSink> + Send>;

/// Abstraction over hardware audio capture for production (`cpal`) and headless integration tests.
pub trait AudioCaptureBackend: Send + Sync {
    fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>>;
    fn start_capture(
        &self,
        device_id: Option<&str>,
        sink_factory: SinkFactory,
    ) -> AppResult<ActiveCaptureStream>;
}

type WriterJoinHandle = JoinHandle<AppResult<Option<VoiceoverRecordingResult>>>;

/// Handle controlling a running voiceover capture and its background WAV writer thread.
pub struct VoiceoverRecorderHandle {
    device_name: String,
    capture: ActiveCaptureStream,
    cancel_writer: Arc<AtomicBool>,
    writer_handle: Option<WriterJoinHandle>,
    /// Reserve the final name without overwriting an earlier take. Keep ownership
    /// until Stop succeeds so Cancel/Drop also delete a take whose backend reached EOF.
    target_guard: TempFileGuard,
}

impl VoiceoverRecorderHandle {
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Stop audio capture, drain buffered PCM samples, and finalize the `.wav` file atomically.
    pub fn stop_and_finalize(mut self) -> AppResult<VoiceoverRecordingResult> {
        // Stopping capture joins the capture thread and drops the last SyncSender,
        // signalling clean EOF to the writer thread after all buffered chunks drain.
        self.capture.stop();
        let writer_handle = self
            .writer_handle
            .take()
            .ok_or_else(|| AppError::Voiceover("Voiceover writer already stopped".to_string()))?;
        let outcome = writer_handle
            .join()
            .map_err(|_| AppError::Voiceover("Voiceover writer thread panicked".to_string()))??;
        let result = outcome
            .ok_or_else(|| AppError::Voiceover("Voiceover recording was cancelled".to_string()))?;
        self.target_guard.disarm();
        Ok(result)
    }

    /// Stop capture immediately, abort WAV finalization, and delete any partial temp file.
    pub fn cancel(mut self) {
        self.cancel_writer.store(true, Ordering::Release);
        self.capture.stop();
        if let Some(writer_handle) = self.writer_handle.take() {
            let _ = writer_handle.join();
        }
    }
}

impl Drop for VoiceoverRecorderHandle {
    fn drop(&mut self) {
        self.cancel_writer.store(true, Ordering::Release);
        self.capture.stop();
        if let Some(writer_handle) = self.writer_handle.take() {
            let _ = writer_handle.join();
        }
    }
}

/// Start a voiceover recording session using the provided [`AudioCaptureBackend`].
pub fn start_recording_with_backend(
    backend: &dyn AudioCaptureBackend,
    device_id: Option<&str>,
    target_path: PathBuf,
    event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
) -> AppResult<VoiceoverRecorderHandle> {
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let target_guard = TempFileGuard::reserve(target_path.clone())?;
    let cancel_writer = Arc::new(AtomicBool::new(false));
    let aborted = Arc::new(AtomicBool::new(false));
    let fatal_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let writer_slot: Arc<Mutex<Option<WriterJoinHandle>>> = Arc::new(Mutex::new(None));

    let cancel_for_factory = Arc::clone(&cancel_writer);
    let aborted_for_factory = Arc::clone(&aborted);
    let fatal_for_factory = Arc::clone(&fatal_error);
    let event_for_factory = event_tx.clone();
    let writer_slot_for_factory = Arc::clone(&writer_slot);
    let target_for_factory = target_path.clone();

    let sink_factory: SinkFactory = Box::new(move |sample_rate: u32, channels: usize| {
        let mut wav_writer = WavPcmMonoWriter::create(&target_for_factory, sample_rate)?;
        let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<i16>>(PCM_CHANNEL_CAPACITY);
        let sink = VoiceoverPcmSink::new(
            pcm_tx,
            channels,
            Arc::clone(&aborted_for_factory),
            Arc::clone(&cancel_for_factory),
            Arc::clone(&fatal_for_factory),
            event_for_factory.clone(),
        );

        let cancel_flag = Arc::clone(&cancel_for_factory);
        let aborted_flag = Arc::clone(&aborted_for_factory);
        let fatal_err = Arc::clone(&fatal_for_factory);
        let meter_tx = event_for_factory;
        let final_target = target_for_factory;

        let handle = thread::Builder::new()
            .name("buzzercut-vo-writer".to_string())
            .spawn(move || -> AppResult<Option<VoiceoverRecordingResult>> {
                let mut last_meter = Instant::now();
                let mut meter = MeterAccumulator::default();

                loop {
                    if cancel_flag.load(Ordering::Acquire) {
                        // Drop `wav_writer` -> `TempFileGuard` deletes partial temp file.
                        return Ok(None);
                    }
                    match pcm_rx.recv_timeout(Duration::from_millis(25)) {
                        Ok(chunk) => {
                            if cancel_flag.load(Ordering::Acquire) {
                                return Ok(None);
                            }
                            if let Err(err) = wav_writer.write_mono_i16(&chunk) {
                                let msg = err.to_string();
                                let recorded = if let Ok(mut g) = fatal_err.lock() {
                                    if g.is_none() {
                                        *g = Some(msg.clone());
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                                aborted_flag.store(true, Ordering::Release);
                                if recorded {
                                    let _ = meter_tx.try_send(VoiceoverEvent::Error(msg));
                                }
                                return Err(err);
                            }

                            meter.push_samples(&chunk);

                            if last_meter.elapsed() >= METER_INTERVAL {
                                let _ = meter_tx.try_send(VoiceoverEvent::Level(
                                    meter.take_level(wav_writer.duration_secs()),
                                ));
                                last_meter = Instant::now();
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if aborted_flag.load(Ordering::Acquire) {
                                break;
                            }
                            if last_meter.elapsed() >= METER_INTERVAL {
                                let _ = meter_tx.try_send(VoiceoverEvent::Level(
                                    meter.take_level(wav_writer.duration_secs()),
                                ));
                                last_meter = Instant::now();
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }

                if cancel_flag.load(Ordering::Acquire) {
                    return Ok(None);
                }

                if let Ok(guard) = fatal_err.lock() {
                    if let Some(ref msg) = *guard {
                        return Err(AppError::Voiceover(msg.clone()));
                    }
                }

                if aborted_flag.load(Ordering::Acquire) {
                    return Err(AppError::Voiceover(
                        "Voiceover recording aborted due to an audio capture error".to_string(),
                    ));
                }

                let res = wav_writer.finalize(&final_target)?;
                Ok(Some(res))
            })
            .map_err(|e| {
                AppError::Voiceover(format!("Failed to spawn audio writer thread: {e}"))
            })?;

        if let Ok(mut slot) = writer_slot_for_factory.lock() {
            *slot = Some(handle);
        }
        Ok(sink)
    });

    let capture = match backend.start_capture(device_id, sink_factory) {
        Ok(stream) => stream,
        Err(err) => {
            cancel_writer.store(true, Ordering::Release);
            if let Ok(mut slot) = writer_slot.lock() {
                if let Some(handle) = slot.take() {
                    let _ = handle.join();
                }
            }
            return Err(err);
        }
    };

    let writer_handle = writer_slot
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
        .ok_or_else(|| {
            cancel_writer.store(true, Ordering::Release);
            AppError::Voiceover("Capture backend did not initialize PCM sink".to_string())
        })?;

    let device_name = capture.device_name.clone();
    Ok(VoiceoverRecorderHandle {
        device_name,
        capture,
        cancel_writer,
        writer_handle: Some(writer_handle),
        target_guard,
    })
}

/// Production OS audio capture backend using `cpal` (CoreAudio, WASAPI, ALSA/PulseAudio/PipeWire).
pub struct CpalCaptureBackend;

impl CpalCaptureBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CpalCaptureBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Enumerate OS audio input devices via `cpal`.
pub fn list_audio_input_devices() -> AppResult<Vec<AudioInputDevice>> {
    CpalCaptureBackend::new().list_devices()
}

/// Start recording using the production `cpal` backend.
pub fn start_recording(
    device_id: Option<&str>,
    target_path: PathBuf,
    event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
) -> AppResult<VoiceoverRecorderHandle> {
    start_recording_with_backend(&CpalCaptureBackend::new(), device_id, target_path, event_tx)
}

/// Maximum attempts for retrying transient `cpal::ErrorKind::DeviceBusy` errors.
const DEVICE_BUSY_MAX_ATTEMPTS: usize = 4;

/// Delay between retries when a device reports `cpal::ErrorKind::DeviceBusy`.
const DEVICE_BUSY_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Format a CPAL error into a user-facing message tailored to `err.kind()` without a trailing period.
fn format_cpal_error_message(context: &str, err: &cpal::Error) -> String {
    let raw_msg = err
        .message()
        .map(str::trim)
        .map(|m| m.trim_end_matches('.'))
        .filter(|m| !m.is_empty());

    let detail = match err.kind() {
        cpal::ErrorKind::DeviceBusy => match raw_msg {
            Some(msg) => format!(
                "microphone is temporarily busy or in use by another application or audio service ({})",
                msg
            ),
            None => "microphone is temporarily busy or in use by another application or audio service"
                .to_string(),
        },
        cpal::ErrorKind::PermissionDenied => match raw_msg {
            Some(msg) => format!("microphone permission was denied ({})", msg),
            None => "microphone permission was denied".to_string(),
        },
        cpal::ErrorKind::DeviceNotAvailable => match raw_msg {
            Some(msg) => format!("microphone is unavailable or disconnected ({})", msg),
            None => "microphone is unavailable or disconnected".to_string(),
        },
        _ => err.to_string().trim().trim_end_matches('.').to_string(),
    };

    format!("{context}: {detail}")
}

/// Convert a CPAL error into an [`AppError::Voiceover`] with kind-accurate diagnostics.
fn format_cpal_error(context: &str, err: &cpal::Error) -> AppError {
    AppError::Voiceover(format_cpal_error_message(context, err))
}

/// Retry a fallible CPAL operation a bounded number of times on transient `ErrorKind::DeviceBusy`.
fn retry_on_device_busy_with_delay<T, F>(
    max_attempts: usize,
    retry_delay: Duration,
    mut op: F,
) -> Result<T, cpal::Error>
where
    F: FnMut() -> Result<T, cpal::Error>,
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if err.kind() == cpal::ErrorKind::DeviceBusy && attempt + 1 < attempts => {
                if !retry_delay.is_zero() {
                    thread::sleep(retry_delay);
                }
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("attempts >= 1 always returns inside the loop")
}

fn retry_on_device_busy<T, F>(op: F) -> Result<T, cpal::Error>
where
    F: FnMut() -> Result<T, cpal::Error>,
{
    retry_on_device_busy_with_delay(DEVICE_BUSY_MAX_ATTEMPTS, DEVICE_BUSY_RETRY_DELAY, op)
}

/// When falling back to Linux ALSA, prefer `"alsa:pipewire"` or `"alsa:pulse"` bridge PCMs
/// over `"alsa:default"` or raw hardware PCMs (which fail with `EBUSY` while a sound server
/// holds the card exclusively).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn prefer_alsa_bridge_default<T>(devices: &mut [(AudioInputDevice, T)]) -> bool {
    let bridge_idx = devices
        .iter()
        .position(|(d, _)| d.id == "alsa:pipewire")
        .or_else(|| devices.iter().position(|(d, _)| d.id == "alsa:pulse"));
    let Some(idx) = bridge_idx else {
        return false;
    };
    for (dev, _) in devices.iter_mut() {
        dev.is_default = false;
    }
    devices[idx].0.is_default = true;
    true
}

fn device_display_name(device: &cpal::Device, fallback_idx: usize) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Microphone {}", fallback_idx + 1))
}

fn enumerate_cpal_devices(host: &cpal::Host) -> AppResult<Vec<(AudioInputDevice, cpal::Device)>> {
    let default_device = host.default_input_device();
    // Resolve the default device's concrete `DeviceId` so matching works on Windows WASAPI,
    // where `default_input_device()` returns `DeviceHandle::DefaultInput` and `PartialEq`
    // against enumerated `DeviceHandle::Specific` endpoints always returns `false`.
    let default_device_id = default_device
        .as_ref()
        .and_then(|d| d.id().ok())
        .map(|id| id.to_string());

    let devices_iter = host
        .input_devices()
        .map_err(|e| format_cpal_error("Failed to enumerate audio input devices", &e))?;

    let mut out = Vec::new();
    let mut name_counts = std::collections::HashMap::<String, usize>::new();
    let mut default_marked = false;

    for (idx, device) in devices_iter.enumerate() {
        let name = device_display_name(&device, idx);
        let occurrence = name_counts.entry(name.clone()).or_insert(0);
        let device_id = device.id().ok().map(|id| id.to_string());
        let id = device_id
            .clone()
            .unwrap_or_else(|| format!("mic:{}:{}", *occurrence, name));
        *occurrence += 1;

        let is_default = if !default_marked {
            match (&default_device_id, &device_id) {
                (Some(def_id), Some(dev_id)) => def_id == dev_id,
                _ => default_device
                    .as_ref()
                    .is_some_and(|default| default == &device),
            }
        } else {
            false
        };
        if is_default {
            default_marked = true;
        }

        out.push((
            AudioInputDevice {
                id,
                name,
                is_default,
            },
            device,
        ));
    }

    // If the OS reports a valid default input device that was omitted from `input_devices()`
    // (e.g., Linux ALSA virtual `"default"` missing from `snd_device_name_hint`), prepend it
    // so both device listing and default capture use the real system default instead of `out[0]`.
    if !default_marked && !out.is_empty() {
        if let (Some(default_dev), Some(id)) = (default_device, default_device_id) {
            let name = device_display_name(&default_dev, 0);
            out.insert(
                0,
                (
                    AudioInputDevice {
                        id,
                        name,
                        is_default: true,
                    },
                    default_dev,
                ),
            );
            default_marked = true;
        }
    }

    #[cfg(target_os = "linux")]
    if host.id() == cpal::HostId::Alsa && prefer_alsa_bridge_default(&mut out) {
        default_marked = true;
    }

    if !default_marked {
        if let Some((first, _)) = out.first_mut() {
            first.is_default = true;
        }
    }

    Ok(out)
}

fn is_supported_pcm_format(fmt: SampleFormat) -> bool {
    matches!(
        fmt,
        SampleFormat::F32
            | SampleFormat::F64
            | SampleFormat::I8
            | SampleFormat::I16
            | SampleFormat::I24
            | SampleFormat::I32
            | SampleFormat::I64
            | SampleFormat::U8
            | SampleFormat::U16
            | SampleFormat::U24
            | SampleFormat::U32
            | SampleFormat::U64
    )
}

/// Ordering key for selecting the best supported PCM input configuration (lower wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct InputConfigRank {
    low_bit_depth: u8,
    low_sample_rate: u8,
    format_rank: u8,
    rate_tier: u8,
    rate_tiebreak: u32,
    channel_tier: u8,
    channels: u16,
}

/// Select the best supported PCM input config across both continuous and discrete
/// `SupportedStreamConfigRange` entries, preferring F32/I16, 48 kHz / 44.1 kHz, and mono/stereo.
fn select_best_pcm_input_config<I>(ranges: I) -> Option<SupportedStreamConfig>
where
    I: IntoIterator<Item = cpal::SupportedStreamConfigRange>,
{
    let mut best: Option<(InputConfigRank, SupportedStreamConfig)> = None;

    for range in ranges {
        let fmt = range.sample_format();
        if !is_supported_pcm_format(fmt) || range.channels() == 0 {
            continue;
        }
        let format_rank: u8 = match fmt {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 1,
            SampleFormat::I32 => 2,
            SampleFormat::I24 => 3,
            SampleFormat::F64 => 4,
            _ => 5,
        };
        let target_rate = if range.min_sample_rate() <= 48_000 && range.max_sample_rate() >= 48_000
        {
            48_000
        } else if range.min_sample_rate() <= 44_100 && range.max_sample_rate() >= 44_100 {
            44_100
        } else {
            range.max_sample_rate()
        };
        if target_rate == 0 {
            continue;
        }
        let (rate_tier, rate_tiebreak): (u8, u32) = match target_rate {
            48_000 => (0, 0),
            44_100 => (1, 0),
            r if r > 44_100 => (2, r.abs_diff(48_000)),
            r => (3, u32::MAX - r),
        };
        let channel_tier: u8 = match range.channels() {
            1 => 0,
            2 => 1,
            _ => 2,
        };
        let rank = InputConfigRank {
            low_bit_depth: u8::from(format_rank > 4),
            low_sample_rate: u8::from(rate_tier == 3),
            format_rank,
            rate_tier,
            rate_tiebreak,
            channel_tier,
            channels: range.channels(),
        };
        let candidate = range.with_sample_rate(target_rate);
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, candidate));
        }
    }

    best.map(|(_, cfg)| cfg)
}

/// Only fall through from `default_input_config()` to `supported_input_configs()` when the
/// device's default config is unsupported; avoid a redundant failing probe on busy, denied,
/// or disconnected devices.
fn should_fallback_to_supported_configs(err: &cpal::Error) -> bool {
    matches!(
        err.kind(),
        cpal::ErrorKind::UnsupportedConfig | cpal::ErrorKind::UnsupportedOperation
    )
}

/// When a device's default input format is `I24` (where 24-in-32 passthrough can vary across
/// drivers), prefer an `F32` or `I16` configuration from `supported_input_configs()` if available,
/// falling back to `default_cfg` if only `I24` or lower-quality formats are supported.
fn prefer_f32_or_i16_over_i24_default<I>(
    default_cfg: SupportedStreamConfig,
    ranges: I,
) -> SupportedStreamConfig
where
    I: IntoIterator<Item = cpal::SupportedStreamConfigRange>,
{
    if default_cfg.sample_format() != SampleFormat::I24 {
        return default_cfg;
    }
    if let Some(best) = select_best_pcm_input_config(ranges) {
        if matches!(best.sample_format(), SampleFormat::F32 | SampleFormat::I16) {
            return best;
        }
    }
    default_cfg
}

/// Target capture fragment size (~45 ms) for Linux PulseAudio / `pipewire-pulse`.
///
/// CPAL 0.18 maps `BufferSize::Default` on PulseAudio to `fragment_size = u32::MAX`
/// (which defaults to ~2s in PulseAudio / `pipewire-pulse`, stalling startup and causing
/// multi-second bursts), while `BufferSize::Fixed(frames)` sets both `fragment_size` and
/// `max_length` to `frames` with `adjust_latency = true`. Clamping to `[1024, 4096]` frames
/// keeps callbacks smooth (~22 Hz) while staying >= PipeWire's default 1024-frame quantum
/// and avoiding single-fragment overruns.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pulseaudio_capture_buffer_size(sample_rate: u32, supported: SupportedBufferSize) -> BufferSize {
    match supported {
        SupportedBufferSize::Range { min, max } if min <= max && max > 0 => {
            let target = ((u64::from(sample_rate) * 45) / 1000).clamp(1024, 4096) as u32;
            let clamped = target.clamp(min.max(1), max);
            BufferSize::Fixed(clamped)
        }
        _ => BufferSize::Default,
    }
}

/// Negotiate a supported PCM input stream config: try `default_input_config()` first,
/// then fall back to `supported_input_configs()` preferring F32/I16 at 48 kHz / 44.1 kHz.
fn negotiate_pcm_input_config(device: &cpal::Device) -> AppResult<SupportedStreamConfig> {
    let unsupported_default_fmt = match retry_on_device_busy(|| device.default_input_config()) {
        Ok(default_cfg) => {
            if default_cfg.sample_format() == SampleFormat::I24 {
                if let Ok(ranges) = retry_on_device_busy(|| device.supported_input_configs()) {
                    return Ok(prefer_f32_or_i16_over_i24_default(default_cfg, ranges));
                }
                return Ok(default_cfg);
            }
            if is_supported_pcm_format(default_cfg.sample_format()) {
                return Ok(default_cfg);
            }
            Some(format!("{:?}", default_cfg.sample_format()))
        }
        Err(err) if should_fallback_to_supported_configs(&err) => None,
        Err(err) => {
            return Err(format_cpal_error(
                "Could not query microphone input format",
                &err,
            ));
        }
    };

    let ranges = retry_on_device_busy(|| device.supported_input_configs())
        .map_err(|e| format_cpal_error("Could not query supported microphone formats", &e))?;

    select_best_pcm_input_config(ranges).ok_or_else(|| {
        let fmt_desc = unsupported_default_fmt.unwrap_or_else(|| "unknown".to_string());
        AppError::Voiceover(format!("Unsupported audio sample format: {}", fmt_desc))
    })
}

/// Transient xruns, automatic route changes, and realtime-scheduling denials are non-fatal
/// in CPAL 0.18 and must not abort and discard an active voiceover recording.
fn is_fatal_stream_error(err: &cpal::Error) -> bool {
    !matches!(
        err.kind(),
        cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
    )
}

fn build_pcm_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    sink: VoiceoverPcmSink,
) -> AppResult<cpal::Stream>
where
    T: SizedSample + PcmSampleToF32,
{
    retry_on_device_busy(|| {
        let data_sink = sink.clone();
        let err_sink = sink.clone();
        device.build_input_stream(
            *config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if data_sink.is_aborted() {
                    return;
                }
                data_sink.push_interleaved_samples(data);
            },
            move |err| {
                if !is_fatal_stream_error(&err) {
                    return;
                }
                err_sink.report_error(format_cpal_error_message("Microphone stream error", &err));
            },
            None,
        )
    })
    .map_err(|e| format_cpal_error("Failed to open microphone input stream", &e))
}

fn build_stream_for_format(
    device: &cpal::Device,
    sample_format: SampleFormat,
    config: &StreamConfig,
    sink: VoiceoverPcmSink,
) -> AppResult<cpal::Stream> {
    match sample_format {
        SampleFormat::F32 => build_pcm_stream::<f32>(device, config, sink),
        SampleFormat::F64 => build_pcm_stream::<f64>(device, config, sink),
        SampleFormat::I8 => build_pcm_stream::<i8>(device, config, sink),
        SampleFormat::I16 => build_pcm_stream::<i16>(device, config, sink),
        SampleFormat::I24 => build_pcm_stream::<cpal::I24>(device, config, sink),
        SampleFormat::I32 => build_pcm_stream::<i32>(device, config, sink),
        SampleFormat::I64 => build_pcm_stream::<i64>(device, config, sink),
        SampleFormat::U8 => build_pcm_stream::<u8>(device, config, sink),
        SampleFormat::U16 => build_pcm_stream::<u16>(device, config, sink),
        SampleFormat::U24 => build_pcm_stream::<cpal::U24>(device, config, sink),
        SampleFormat::U32 => build_pcm_stream::<u32>(device, config, sink),
        SampleFormat::U64 => build_pcm_stream::<u64>(device, config, sink),
        other => Err(AppError::Voiceover(format!(
            "Unsupported audio sample format: {:?}",
            other
        ))),
    }
}

impl AudioCaptureBackend for CpalCaptureBackend {
    fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>> {
        let host = cpal::default_host();
        let pairs = enumerate_cpal_devices(&host)?;
        Ok(pairs.into_iter().map(|(info, _)| info).collect())
    }

    fn start_capture(
        &self,
        device_id: Option<&str>,
        sink_factory: SinkFactory,
    ) -> AppResult<ActiveCaptureStream> {
        let requested_id = device_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let (ready_tx, ready_rx) = mpsc::channel::<AppResult<(String, u32)>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        // Run `cpal::Stream` on a dedicated OS thread because `cpal::Stream` is `!Send`
        // on macOS CoreAudio and Windows WASAPI.
        let thread_handle = thread::Builder::new()
            .name("buzzercut-vo-capture".to_string())
            .spawn(move || {
                let init_result = (|| -> AppResult<(String, u32, cpal::Stream)> {
                    let host = cpal::default_host();
                    let pairs = enumerate_cpal_devices(&host)?;
                    let (device_name, device) = match requested_id.as_deref() {
                        Some(id) => {
                            let (info, dev) = pairs
                                .into_iter()
                                .find(|(info, _)| info.id == id)
                                .ok_or_else(|| {
                                    AppError::Voiceover(format!(
                                        "Selected microphone '{}' is no longer available",
                                        id
                                    ))
                                })?;
                            (info.name, dev)
                        }
                        None => {
                            if let Some((info, dev)) =
                                pairs.into_iter().find(|(info, _)| info.is_default)
                            {
                                (info.name, dev)
                            } else if let Some(default_dev) = host.default_input_device() {
                                if default_dev.id().is_ok() {
                                    (device_display_name(&default_dev, 0), default_dev)
                                } else {
                                    return Err(AppError::Voiceover(
                                        "No microphone input device found. Connect a microphone and check OS audio permissions."
                                            .to_string(),
                                    ));
                                }
                            } else {
                                return Err(AppError::Voiceover(
                                    "No microphone input device found. Connect a microphone and check OS audio permissions."
                                        .to_string(),
                                ));
                            }
                        }
                    };

                    let supported = negotiate_pcm_input_config(&device)?;
                    let sample_format = supported.sample_format();
                    let stream_config: StreamConfig = {
                        #[cfg(target_os = "linux")]
                        {
                            let mut cfg: StreamConfig = supported.into();
                            if host.id() == cpal::HostId::PulseAudio {
                                cfg.buffer_size = pulseaudio_capture_buffer_size(
                                    cfg.sample_rate,
                                    *supported.buffer_size(),
                                );
                            }
                            cfg
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            supported.into()
                        }
                    };
                    let sample_rate = stream_config.sample_rate;
                    let channels = usize::from(stream_config.channels);

                    let sink = sink_factory(sample_rate, channels)?;
                    let stream =
                        build_stream_for_format(&device, sample_format, &stream_config, sink)?;
                    retry_on_device_busy(|| stream.play())
                        .map_err(|e| format_cpal_error("Failed to start microphone capture", &e))?;

                    Ok((device_name, sample_rate, stream))
                })();

                match init_result {
                    Ok((name, sample_rate, stream)) => {
                        let _ = ready_tx.send(Ok((name, sample_rate)));
                        // Keep stream alive until stop signal is received.
                        let _ = stop_rx.recv();
                        drop(stream);
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                    }
                }
            })
            .map_err(|e| {
                AppError::Voiceover(format!("Failed to spawn microphone capture thread: {e}"))
            })?;

        match ready_rx.recv() {
            Ok(Ok((device_name, sample_rate))) => Ok(ActiveCaptureStream::new(
                device_name,
                sample_rate,
                move || {
                    let _ = stop_tx.send(());
                    let _ = thread_handle.join();
                },
            )),
            Ok(Err(err)) => {
                let _ = thread_handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread_handle.join();
                Err(AppError::Voiceover(
                    "Microphone capture thread terminated during startup".to_string(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct SineCaptureBackend {
        sample_rate: u32,
        channels: usize,
        duration_secs: f64,
    }

    impl AudioCaptureBackend for SineCaptureBackend {
        fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>> {
            Ok(vec![AudioInputDevice {
                id: "mic:0:Test Mic".to_string(),
                name: "Test Mic".to_string(),
                is_default: true,
            }])
        }

        fn start_capture(
            &self,
            device_id: Option<&str>,
            sink_factory: SinkFactory,
        ) -> AppResult<ActiveCaptureStream> {
            if let Some(id) = device_id {
                if id != "mic:0:Test Mic" {
                    return Err(AppError::Voiceover(format!(
                        "Selected microphone '{}' is no longer available",
                        id
                    )));
                }
            }
            let sink = sink_factory(self.sample_rate, self.channels)?;
            let total_frames = (self.sample_rate as f64 * self.duration_secs).round() as usize;
            let sample_rate = self.sample_rate;
            let channels = self.channels;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_for_thread = Arc::clone(&stop);

            let handle = thread::spawn(move || {
                let mut frames_sent = 0usize;
                let chunk_frames = 512usize;
                while frames_sent < total_frames && !stop_for_thread.load(Ordering::Acquire) {
                    let count = (total_frames - frames_sent).min(chunk_frames);
                    let mut buf = Vec::with_capacity(count * channels);
                    for i in 0..count {
                        let t = (frames_sent + i) as f32 / sample_rate as f32;
                        let val = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.5;
                        for _ in 0..channels {
                            buf.push(val);
                        }
                    }
                    sink.push_interleaved_f32(&buf);
                    frames_sent += count;
                }
            });

            Ok(ActiveCaptureStream::new(
                "Test Mic".to_string(),
                self.sample_rate,
                move || {
                    stop.store(true, Ordering::Release);
                    let _ = handle.join();
                },
            ))
        }
    }

    #[test]
    fn test_wav_header_and_finalize_roundtrip() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("take1.wav");
        let backend = SineCaptureBackend {
            sample_rate: 48_000,
            channels: 2,
            duration_secs: 0.25,
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(32);
        let handle = start_recording_with_backend(&backend, None, target.clone(), tx).unwrap();
        // Allow producer thread to finish writing 0.25s of stereo PCM.
        thread::sleep(Duration::from_millis(80));
        let res = handle.stop_and_finalize().unwrap();
        assert_eq!(res.output_path, target);
        assert_eq!(res.sample_rate, 48_000);
        assert_eq!(res.channels, 1);
        assert!((res.duration_secs - 0.25).abs() < 0.01);

        let bytes = std::fs::read(&target).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[36..40], b"data");
        let data_len = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 44 + data_len);
        assert_eq!(data_len, 12_000 * 2);
    }

    #[test]
    fn test_short_recording_rejected_and_temp_cleaned() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("too_short.wav");
        let backend = SineCaptureBackend {
            sample_rate: 48_000,
            channels: 1,
            duration_secs: 0.02,
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let handle = start_recording_with_backend(&backend, None, target.clone(), tx).unwrap();
        thread::sleep(Duration::from_millis(40));
        let err = handle.stop_and_finalize().unwrap_err();
        assert!(err.to_string().contains("too short"));
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_cancel_removes_temp_file() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("cancelled.wav");
        let backend = SineCaptureBackend {
            sample_rate: 48_000,
            channels: 1,
            duration_secs: 0.5,
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let handle = start_recording_with_backend(&backend, None, target.clone(), tx).unwrap();
        handle.cancel();
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_voiceover_existing_destination_is_preserved() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("existing.wav");
        std::fs::write(&target, b"previous saved voiceover").unwrap();
        let backend = SineCaptureBackend {
            sample_rate: 48_000,
            channels: 1,
            duration_secs: 0.25,
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let result = start_recording_with_backend(&backend, None, target.clone(), tx);
        if let Ok(handle) = result {
            thread::sleep(Duration::from_millis(80));
            let _ = handle.stop_and_finalize();
        }
        assert!(std::fs::read(&target).unwrap() == b"previous saved voiceover");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn test_voiceover_cancel_after_capture_eof_removes_take() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("cancelled_after_eof.wav");
        let backend = SineCaptureBackend {
            sample_rate: 48_000,
            channels: 1,
            duration_secs: 0.25,
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let handle = start_recording_with_backend(&backend, None, target.clone(), tx).unwrap();
        // The finite backend can reach EOF before the user clicks Discard.
        thread::sleep(Duration::from_millis(80));
        handle.cancel();
        assert!(
            !target.exists(),
            "Discard must remove even an already finalized take"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_supported_pcm_format_check_rejects_dsd() {
        assert!(is_supported_pcm_format(SampleFormat::F32));
        assert!(is_supported_pcm_format(SampleFormat::I16));
        assert!(is_supported_pcm_format(SampleFormat::I24));
        assert!(is_supported_pcm_format(SampleFormat::U24));
        assert!(is_supported_pcm_format(SampleFormat::U64));
        assert!(!is_supported_pcm_format(SampleFormat::DsdU8));
        assert!(!is_supported_pcm_format(SampleFormat::DsdU16));
        assert!(!is_supported_pcm_format(SampleFormat::DsdU32));
    }

    #[test]
    fn test_sink_overflow_records_fatal_error_and_aborts_without_blocking() {
        let (pcm_tx, _pcm_rx) = mpsc::sync_channel::<Vec<i16>>(1);
        let aborted = Arc::new(AtomicBool::new(false));
        let cancel_writer = Arc::new(AtomicBool::new(false));
        let fatal_error = Arc::new(Mutex::new(None));
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);
        let sink = VoiceoverPcmSink::new(
            pcm_tx,
            1,
            Arc::clone(&aborted),
            cancel_writer,
            Arc::clone(&fatal_error),
            event_tx,
        );

        // Fill capacity=1 channel
        sink.push_mono_i16(vec![100; 16]);
        assert!(!sink.is_aborted());

        // Second send overflows without blocking, marks aborted, and emits error event
        sink.push_mono_i16(vec![200; 16]);
        assert!(sink.is_aborted());
        assert!(fatal_error
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|m| m.contains("overflowed")));
        assert!(matches!(
            event_rx.try_recv(),
            Ok(VoiceoverEvent::Error(msg)) if msg.contains("overflowed")
        ));
    }

    #[test]
    fn test_report_error_does_not_block_when_fatal_error_mutex_is_held() {
        let (pcm_tx, _pcm_rx) = mpsc::sync_channel::<Vec<i16>>(1);
        let aborted = Arc::new(AtomicBool::new(false));
        let cancel_writer = Arc::new(AtomicBool::new(false));
        let fatal_error = Arc::new(Mutex::new(None));
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
        let sink = VoiceoverPcmSink::new(
            pcm_tx,
            1,
            Arc::clone(&aborted),
            cancel_writer,
            Arc::clone(&fatal_error),
            event_tx,
        );

        let _held_guard = fatal_error.lock().unwrap();
        sink.report_error("contended callback error".to_string());
        assert!(sink.is_aborted());
    }

    #[test]
    fn test_select_best_pcm_input_config_prefers_48k_and_44k_over_8k() {
        use cpal::{SupportedBufferSize, SupportedStreamConfigRange};

        let make_discrete = |channels: u16, rate: u32, fmt: SampleFormat| {
            SupportedStreamConfigRange::new(channels, rate, rate, SupportedBufferSize::Unknown, fmt)
        };

        // Discrete ascending ranges (CoreAudio / WASAPI / discrete ALSA): must pick 48 kHz, not 8 kHz.
        let picked = select_best_pcm_input_config([
            make_discrete(2, 8_000, SampleFormat::F32),
            make_discrete(2, 16_000, SampleFormat::F32),
            make_discrete(2, 44_100, SampleFormat::F32),
            make_discrete(2, 48_000, SampleFormat::F32),
            make_discrete(2, 96_000, SampleFormat::F32),
        ])
        .unwrap();
        assert_eq!(picked.sample_rate(), 48_000);
        assert_eq!(picked.sample_format(), SampleFormat::F32);

        // When 48 kHz is absent, must prefer 44.1 kHz over 8 kHz.
        let picked_44k = select_best_pcm_input_config([
            make_discrete(2, 8_000, SampleFormat::F32),
            make_discrete(2, 16_000, SampleFormat::F32),
            make_discrete(2, 44_100, SampleFormat::F32),
        ])
        .unwrap();
        assert_eq!(picked_44k.sample_rate(), 44_100);

        // Must prefer 48 kHz I16 over 8 kHz F32.
        let picked_good_rate = select_best_pcm_input_config([
            make_discrete(2, 8_000, SampleFormat::F32),
            make_discrete(2, 48_000, SampleFormat::I16),
        ])
        .unwrap();
        assert_eq!(picked_good_rate.sample_rate(), 48_000);
        assert_eq!(picked_good_rate.sample_format(), SampleFormat::I16);

        // Must prefer mono/stereo over high-channel-count modes at equal format and rate.
        let picked_ch = select_best_pcm_input_config([
            make_discrete(16, 48_000, SampleFormat::F32),
            make_discrete(2, 48_000, SampleFormat::F32),
            make_discrete(1, 48_000, SampleFormat::F32),
        ])
        .unwrap();
        assert_eq!(picked_ch.channels(), 1);

        // DSD-only configs must be rejected.
        assert!(
            select_best_pcm_input_config([make_discrete(2, 48_000, SampleFormat::DsdU8)]).is_none()
        );
    }

    #[test]
    fn test_is_fatal_stream_error_ignores_non_fatal_cpal_kinds() {
        assert!(!is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::Xrun
        )));
        assert!(!is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::DeviceChanged
        )));
        assert!(!is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::RealtimeDenied
        )));
        assert!(is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::DeviceNotAvailable
        )));
        assert!(is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::StreamInvalidated
        )));
        assert!(is_fatal_stream_error(&cpal::Error::new(
            cpal::ErrorKind::PermissionDenied
        )));
    }

    #[test]
    fn test_format_cpal_error_distinguishes_busy_permission_and_unavailable() {
        let busy = format_cpal_error(
            "Could not query microphone input format",
            &cpal::Error::new(cpal::ErrorKind::DeviceBusy),
        );
        let busy_str = busy.to_string();
        assert!(busy_str.contains("temporarily busy"));
        assert!(busy_str.contains("in use by another application or audio service"));
        assert!(
            !busy_str.to_lowercase().contains("permission"),
            "DeviceBusy error must not blame OS permissions: {}",
            busy_str
        );
        assert!(
            !busy_str.ends_with('.'),
            "Formatted error should not end with trailing period: {}",
            busy_str
        );

        let busy_with_msg = format_cpal_error(
            "Failed to open microphone input stream",
            &cpal::Error::with_message(cpal::ErrorKind::DeviceBusy, "AUDCLNT_E_DEVICE_IN_USE."),
        );
        let busy_msg_str = busy_with_msg.to_string();
        assert!(busy_msg_str.contains("in use by another application"));
        assert!(busy_msg_str.contains("AUDCLNT_E_DEVICE_IN_USE"));
        assert!(!busy_msg_str.contains("..)"));

        let denied = format_cpal_error(
            "Could not query microphone input format",
            &cpal::Error::new(cpal::ErrorKind::PermissionDenied),
        );
        assert!(denied
            .to_string()
            .contains("microphone permission was denied"));

        let missing = format_cpal_error(
            "Failed to start microphone capture",
            &cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable),
        );
        assert!(missing
            .to_string()
            .contains("microphone is unavailable or disconnected"));
    }

    #[test]
    fn test_should_fallback_to_supported_configs_only_for_unsupported() {
        assert!(should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::UnsupportedConfig
        )));
        assert!(should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::UnsupportedOperation
        )));
        assert!(!should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::DeviceBusy
        )));
        assert!(!should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::PermissionDenied
        )));
        assert!(!should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::DeviceNotAvailable
        )));
        assert!(!should_fallback_to_supported_configs(&cpal::Error::new(
            cpal::ErrorKind::BackendError
        )));
    }

    #[test]
    fn test_retry_on_device_busy_succeeds_after_transient_errors() {
        let mut attempts = 0usize;
        let result = retry_on_device_busy_with_delay(4, Duration::ZERO, || {
            attempts += 1;
            if attempts < 3 {
                Err(cpal::Error::new(cpal::ErrorKind::DeviceBusy))
            } else {
                Ok(42)
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn test_retry_on_device_busy_stops_after_max_attempts() {
        let mut attempts = 0usize;
        let err = retry_on_device_busy_with_delay::<(), _>(4, Duration::ZERO, || {
            attempts += 1;
            Err(cpal::Error::new(cpal::ErrorKind::DeviceBusy))
        })
        .unwrap_err();
        assert_eq!(err.kind(), cpal::ErrorKind::DeviceBusy);
        assert_eq!(attempts, 4);
    }

    #[test]
    fn test_retry_on_device_busy_does_not_retry_non_busy_errors() {
        let mut attempts = 0usize;
        let err = retry_on_device_busy_with_delay::<(), _>(4, Duration::ZERO, || {
            attempts += 1;
            Err(cpal::Error::new(cpal::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(err.kind(), cpal::ErrorKind::PermissionDenied);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn test_prefer_alsa_bridge_default_prefers_pipewire_then_pulse() {
        let make = |id: &str, name: &str, is_default: bool| {
            (
                AudioInputDevice {
                    id: id.to_string(),
                    name: name.to_string(),
                    is_default,
                },
                (),
            )
        };

        let mut both = vec![
            make("alsa:default", "Default Audio Device", true),
            make("alsa:pulse", "PulseAudio Sound Server", false),
            make("alsa:pipewire", "PipeWire Sound Server", false),
            make("alsa:hw:CARD=0,DEV=0", "USB Mic", false),
        ];
        assert!(prefer_alsa_bridge_default(&mut both));
        assert!(!both[0].0.is_default);
        assert!(!both[1].0.is_default);
        assert!(both[2].0.is_default);
        assert!(!both[3].0.is_default);

        let mut pulse_only = vec![
            make("alsa:default", "Default Audio Device", true),
            make("alsa:pulse", "PulseAudio Sound Server", false),
        ];
        assert!(prefer_alsa_bridge_default(&mut pulse_only));
        assert!(!pulse_only[0].0.is_default);
        assert!(pulse_only[1].0.is_default);

        let mut raw_only = vec![
            make("alsa:default", "Default Audio Device", true),
            make("alsa:hw:CARD=0,DEV=0", "USB Mic", false),
        ];
        assert!(!prefer_alsa_bridge_default(&mut raw_only));
        assert!(raw_only[0].0.is_default);
        assert!(!raw_only[1].0.is_default);
    }

    #[test]
    fn test_aborted_without_fatal_error_rejects_finalize_and_cleans_up() {
        struct AbortWithoutMessageBackend;

        impl AudioCaptureBackend for AbortWithoutMessageBackend {
            fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>> {
                Ok(vec![])
            }

            fn start_capture(
                &self,
                _device_id: Option<&str>,
                sink_factory: SinkFactory,
            ) -> AppResult<ActiveCaptureStream> {
                let sink = sink_factory(48_000, 1)?;
                // Push 0.25s of valid audio so duration exceeds MIN_VOICEOVER_DURATION_SECS,
                // then mark `aborted` without populating `fatal_error`.
                sink.push_mono_i16(vec![10_000; 12_000]);
                sink.aborted.store(true, Ordering::Release);
                Ok(ActiveCaptureStream::new(
                    "Test Mic".to_string(),
                    48_000,
                    move || {
                        drop(sink);
                    },
                ))
            }
        }

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("aborted_no_msg.wav");
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let handle =
            start_recording_with_backend(&AbortWithoutMessageBackend, None, target.clone(), tx)
                .unwrap();
        thread::sleep(Duration::from_millis(60));
        let err = handle.stop_and_finalize().unwrap_err();
        assert!(err.to_string().contains("aborted"));
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_cancel_suppresses_spurious_writer_stopped_error() {
        struct SlowStopStreamingBackend;

        impl AudioCaptureBackend for SlowStopStreamingBackend {
            fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>> {
                Ok(vec![])
            }

            fn start_capture(
                &self,
                _device_id: Option<&str>,
                sink_factory: SinkFactory,
            ) -> AppResult<ActiveCaptureStream> {
                let sink = sink_factory(48_000, 1)?;
                let stop = Arc::new(AtomicBool::new(false));
                let stop_for_thread = Arc::clone(&stop);
                let handle = thread::spawn(move || {
                    while !stop_for_thread.load(Ordering::Acquire) {
                        sink.push_interleaved_f32(&[0.25_f32; 256]);
                        thread::sleep(Duration::from_millis(2));
                    }
                });
                Ok(ActiveCaptureStream::new(
                    "Test Mic".to_string(),
                    48_000,
                    move || {
                        // Delay capture stop so the writer thread exits on `cancel_writer`
                        // and drops `pcm_rx` while capture callbacks are still firing.
                        thread::sleep(Duration::from_millis(45));
                        stop.store(true, Ordering::Release);
                        let _ = handle.join();
                    },
                ))
            }
        }

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("cancel_no_spurious_err.wav");
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let handle =
            start_recording_with_backend(&SlowStopStreamingBackend, None, target.clone(), tx)
                .unwrap();
        thread::sleep(Duration::from_millis(15));
        handle.cancel();

        while let Ok(evt) = rx.try_recv() {
            assert!(
                !matches!(evt, VoiceoverEvent::Error(_)),
                "Unexpected error event emitted during normal cancel: {:?}",
                evt
            );
        }
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_meter_flushes_accumulated_samples_on_timeout_without_stale_leak() {
        struct SingleBurstThenIdleBackend;

        impl AudioCaptureBackend for SingleBurstThenIdleBackend {
            fn list_devices(&self) -> AppResult<Vec<AudioInputDevice>> {
                Ok(vec![])
            }

            fn start_capture(
                &self,
                _device_id: Option<&str>,
                sink_factory: SinkFactory,
            ) -> AppResult<ActiveCaptureStream> {
                let sink = sink_factory(48_000, 1)?;
                // Send one burst immediately (< METER_INTERVAL), then stay idle while holding
                // the sink open so the writer emits levels via `RecvTimeoutError::Timeout`.
                sink.push_interleaved_f32(&[0.5_f32; 512]);
                Ok(ActiveCaptureStream::new(
                    "Test Mic".to_string(),
                    48_000,
                    move || {
                        drop(sink);
                    },
                ))
            }
        }

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("meter_timeout_flush.wav");
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let handle =
            start_recording_with_backend(&SingleBurstThenIdleBackend, None, target.clone(), tx)
                .unwrap();

        let mut levels = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while levels.len() < 2 && Instant::now() < deadline {
            while let Ok(evt) = rx.try_recv() {
                if let VoiceoverEvent::Level(level) = evt {
                    levels.push(level);
                }
            }
            if levels.len() < 2 {
                thread::sleep(Duration::from_millis(10));
            }
        }
        handle.cancel();
        assert!(
            levels.len() >= 2,
            "Expected at least 2 meter events on timeout, got {:?}",
            levels
        );
        assert!(
            levels[0].level > 0.4 && levels[0].peak > 0.45,
            "First timeout meter event should flush accumulated burst, got {:?}",
            levels[0]
        );
        assert_eq!(
            levels[1].level, 0.0,
            "Subsequent idle timeout meter event should be zeroed with no stale leak, got {:?}",
            levels[1]
        );
        assert_eq!(levels[1].peak, 0.0);
    }

    #[test]
    fn test_pulseaudio_capture_buffer_size_targets_45ms_and_clamps_range() {
        let wide = SupportedBufferSize::Range {
            min: 1,
            max: 524_288,
        };
        assert_eq!(
            pulseaudio_capture_buffer_size(48_000, wide),
            BufferSize::Fixed(2_160)
        );
        assert_eq!(
            pulseaudio_capture_buffer_size(44_100, wide),
            BufferSize::Fixed(1_984)
        );
        // 16 kHz * 45ms = 720, clamped up to 1024 to avoid shrinking PipeWire quantum.
        assert_eq!(
            pulseaudio_capture_buffer_size(16_000, wide),
            BufferSize::Fixed(1_024)
        );
        // High sample rates cap at 4096 frames.
        assert_eq!(
            pulseaudio_capture_buffer_size(192_000, wide),
            BufferSize::Fixed(4_096)
        );
        // Clamped to device range upper and lower bounds.
        assert_eq!(
            pulseaudio_capture_buffer_size(48_000, SupportedBufferSize::Range { min: 1, max: 512 }),
            BufferSize::Fixed(512)
        );
        assert_eq!(
            pulseaudio_capture_buffer_size(
                48_000,
                SupportedBufferSize::Range {
                    min: 4_096,
                    max: 8_192,
                }
            ),
            BufferSize::Fixed(4_096)
        );
        // Non-Range and invalid ranges fall back to Default.
        assert_eq!(
            pulseaudio_capture_buffer_size(48_000, SupportedBufferSize::Unknown),
            BufferSize::Default
        );
        assert_eq!(
            pulseaudio_capture_buffer_size(48_000, SupportedBufferSize::Range { min: 0, max: 0 }),
            BufferSize::Default
        );
        assert_eq!(
            pulseaudio_capture_buffer_size(
                48_000,
                SupportedBufferSize::Range {
                    min: 2_048,
                    max: 1_024,
                }
            ),
            BufferSize::Default
        );
    }

    #[test]
    fn test_i24_sign_extension_decodes_unsign_extended_negative_samples() {
        let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<i16>>(4);
        let aborted = Arc::new(AtomicBool::new(false));
        let cancel_writer = Arc::new(AtomicBool::new(false));
        let fatal_error = Arc::new(Mutex::new(None));
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
        let sink = VoiceoverPcmSink::new(pcm_tx, 1, aborted, cancel_writer, fatal_error, event_tx);

        // Un-sign-extended 24-in-32 values (upper byte 0x00 even when bit 23 is set):
        // - 0x00C0_0000 => -4_194_304 (-0.5)
        // - 0x0080_0000 => -8_388_608 (-1.0)
        // - 0x00FF_FFFF => -1 (~0.0)
        // - 0x0040_0000 => +4_194_304 (+0.5)
        // - 0xFFC0_0000 => already sign-extended -4_194_304 (-0.5)
        let samples = [
            cpal::I24::new_unchecked(0x00C0_0000),
            cpal::I24::new_unchecked(0x0080_0000),
            cpal::I24::new_unchecked(0x00FF_FFFF),
            cpal::I24::new_unchecked(0x0040_0000),
            cpal::I24::new_unchecked(-4_194_304),
        ];
        sink.push_interleaved_samples(&samples);

        let mono = pcm_rx.try_recv().unwrap();
        assert_eq!(mono.len(), 5);
        assert!(
            (mono[0] - (-16_384)).abs() <= 1,
            "Expected -0.5 (~-16384), got {}",
            mono[0]
        );
        assert_eq!(mono[1], i16::MIN, "Expected -1.0 (i16::MIN)");
        assert_eq!(mono[2], 0, "Expected -1 LSB (~0)");
        assert!(
            (mono[3] - 16_384).abs() <= 1,
            "Expected +0.5 (~+16384), got {}",
            mono[3]
        );
        assert!(
            (mono[4] - (-16_384)).abs() <= 1,
            "Expected sign-extended -0.5 (~-16384), got {}",
            mono[4]
        );
    }

    #[test]
    fn test_prefer_f32_or_i16_over_i24_default() {
        use cpal::SupportedStreamConfigRange;

        let default_i24 =
            SupportedStreamConfig::new(1, 48_000, SupportedBufferSize::Unknown, SampleFormat::I24);
        let picked = prefer_f32_or_i16_over_i24_default(
            default_i24,
            [
                SupportedStreamConfigRange::new(
                    1,
                    48_000,
                    48_000,
                    SupportedBufferSize::Unknown,
                    SampleFormat::I24,
                ),
                SupportedStreamConfigRange::new(
                    1,
                    48_000,
                    48_000,
                    SupportedBufferSize::Unknown,
                    SampleFormat::I16,
                ),
                SupportedStreamConfigRange::new(
                    1,
                    48_000,
                    48_000,
                    SupportedBufferSize::Unknown,
                    SampleFormat::F32,
                ),
            ],
        );
        assert_eq!(picked.sample_format(), SampleFormat::F32);
        assert_eq!(picked.sample_rate(), 48_000);

        // Falls back to I24 default when only I24 (or low-rate) formats are offered.
        let kept_i24 = prefer_f32_or_i16_over_i24_default(
            default_i24,
            [SupportedStreamConfigRange::new(
                1,
                48_000,
                48_000,
                SupportedBufferSize::Unknown,
                SampleFormat::I24,
            )],
        );
        assert_eq!(kept_i24.sample_format(), SampleFormat::I24);

        // Non-I24 defaults are returned unchanged.
        let default_i16 =
            SupportedStreamConfig::new(2, 44_100, SupportedBufferSize::Unknown, SampleFormat::I16);
        let kept_i16 = prefer_f32_or_i16_over_i24_default(
            default_i16,
            [SupportedStreamConfigRange::new(
                1,
                48_000,
                48_000,
                SupportedBufferSize::Unknown,
                SampleFormat::F32,
            )],
        );
        assert_eq!(kept_i16, default_i16);
    }
}
