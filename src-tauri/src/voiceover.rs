use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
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
    guard: TempFileGuard,
    writer: BufWriter<File>,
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
            guard,
            writer,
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
    fatal_error: Arc<Mutex<Option<String>>>,
    event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
}

impl VoiceoverPcmSink {
    fn new(
        tx: SyncSender<Vec<i16>>,
        channels: usize,
        aborted: Arc<AtomicBool>,
        fatal_error: Arc<Mutex<Option<String>>>,
        event_tx: tokio::sync::mpsc::Sender<VoiceoverEvent>,
    ) -> Self {
        Self {
            tx,
            channels: channels.max(1),
            aborted,
            fatal_error,
            event_tx,
        }
    }

    /// Downmix interleaved `f32` samples (`[-1.0, 1.0]`) to mono `i16` and enqueue non-blockingly.
    pub fn push_interleaved_f32(&self, interleaved: &[f32]) {
        if interleaved.is_empty() || self.aborted.load(Ordering::Acquire) {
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
            for &s in frame {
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

    /// Submit pre-mixed mono `i16` samples non-blockingly.
    pub fn push_mono_i16(&self, mono: Vec<i16>) {
        if mono.is_empty() || self.aborted.load(Ordering::Acquire) {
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
                // If the writer already recorded a disk I/O error, preserve it.
                let already_recorded = self
                    .fatal_error
                    .lock()
                    .ok()
                    .is_some_and(|guard| guard.is_some());
                if !already_recorded && !self.aborted.load(Ordering::Acquire) {
                    self.report_error(
                        "Audio writer stopped unexpectedly while recording voiceover".to_string(),
                    );
                }
            }
        }
    }

    /// Record a fatal capture error and notify the frontend once.
    pub fn report_error(&self, message: String) {
        if self.aborted.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(mut guard) = self.fatal_error.lock() {
            if guard.is_none() {
                *guard = Some(message.clone());
            }
        }
        let _ = self.event_tx.try_send(VoiceoverEvent::Error(message));
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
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
                let mut acc_sq = 0.0_f64;
                let mut acc_count = 0u64;
                let mut acc_peak = 0.0_f32;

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
                                aborted_flag.store(true, Ordering::Release);
                                if let Ok(mut g) = fatal_err.lock() {
                                    if g.is_none() {
                                        *g = Some(msg.clone());
                                    }
                                }
                                let _ = meter_tx.try_send(VoiceoverEvent::Error(msg));
                                return Err(err);
                            }

                            for &s in &chunk {
                                let norm = (f32::from(s) / f32::from(i16::MAX)).abs().min(1.0);
                                acc_sq += f64::from(norm) * f64::from(norm);
                                acc_count += 1;
                                if norm > acc_peak {
                                    acc_peak = norm;
                                }
                            }

                            if last_meter.elapsed() >= METER_INTERVAL {
                                let rms = if acc_count > 0 {
                                    (acc_sq / acc_count as f64).sqrt().min(1.0) as f32
                                } else {
                                    0.0
                                };
                                let _ =
                                    meter_tx.try_send(VoiceoverEvent::Level(VoiceoverLevelEvent {
                                        elapsed_secs: wav_writer.duration_secs(),
                                        level: rms,
                                        peak: acc_peak,
                                    }));
                                acc_sq = 0.0;
                                acc_count = 0;
                                acc_peak = 0.0;
                                last_meter = Instant::now();
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if aborted_flag.load(Ordering::Acquire) {
                                break;
                            }
                            if last_meter.elapsed() >= METER_INTERVAL {
                                let _ =
                                    meter_tx.try_send(VoiceoverEvent::Level(VoiceoverLevelEvent {
                                        elapsed_secs: wav_writer.duration_secs(),
                                        level: 0.0,
                                        peak: 0.0,
                                    }));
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

    let devices_iter = host.input_devices().map_err(|e| {
        AppError::Voiceover(format!("Failed to enumerate audio input devices: {}", e))
    })?;

    let mut out = Vec::new();
    let mut name_counts = std::collections::HashMap::<String, usize>::new();
    let mut default_marked = false;

    for (idx, device) in devices_iter.enumerate() {
        let name = device_display_name(&device, idx);
        let occurrence = name_counts.entry(name.clone()).or_insert(0);
        let id = device
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| format!("mic:{}:{}", *occurrence, name));
        *occurrence += 1;

        let is_default = if !default_marked {
            default_device
                .as_ref()
                .is_some_and(|default| default == &device)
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

/// Negotiate a supported PCM input stream config: try `default_input_config()` first,
/// then fall back to `supported_input_configs()` preferring F32/I16 at 48 kHz / 44.1 kHz.
fn negotiate_pcm_input_config(device: &cpal::Device) -> AppResult<SupportedStreamConfig> {
    if let Ok(default_cfg) = device.default_input_config() {
        if is_supported_pcm_format(default_cfg.sample_format()) {
            return Ok(default_cfg);
        }
    }

    let ranges = device.supported_input_configs().map_err(|e| {
        AppError::Voiceover(format!(
            "Could not query supported microphone formats (check OS microphone permission): {}",
            e
        ))
    })?;

    let mut best: Option<(u8, SupportedStreamConfig)> = None;
    for range in ranges {
        let fmt = range.sample_format();
        if !is_supported_pcm_format(fmt) {
            continue;
        }
        let rank = match fmt {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 1,
            SampleFormat::I24 | SampleFormat::I32 => 2,
            SampleFormat::F64 => 3,
            _ => 4,
        };
        let target_rate = if range.min_sample_rate() <= 48_000 && range.max_sample_rate() >= 48_000
        {
            48_000
        } else if range.min_sample_rate() <= 44_100 && range.max_sample_rate() >= 44_100 {
            44_100
        } else {
            range.max_sample_rate()
        };
        let candidate = range.with_sample_rate(target_rate);
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, candidate));
        }
    }

    best.map(|(_, cfg)| cfg).ok_or_else(|| {
        let fmt_desc = device
            .default_input_config()
            .map(|c| format!("{:?}", c.sample_format()))
            .unwrap_or_else(|_| "unknown".to_string());
        AppError::Voiceover(format!("Unsupported audio sample format: {}", fmt_desc))
    })
}

fn build_pcm_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    sink: VoiceoverPcmSink,
) -> AppResult<cpal::Stream>
where
    T: SizedSample + Sample,
    f32: FromSample<T>,
{
    let err_sink = sink.clone();
    device
        .build_input_stream(
            *config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                if sink.is_aborted() {
                    return;
                }
                let f32_samples: Vec<f32> = data.iter().map(|&s| f32::from_sample(s)).collect();
                sink.push_interleaved_f32(&f32_samples);
            },
            move |err| {
                err_sink.report_error(format!("Microphone stream error: {}", err));
            },
            None,
        )
        .map_err(|e| AppError::Voiceover(format!("Failed to open microphone input stream: {}", e)))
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
                    let (info, device) = match requested_id.as_deref() {
                        Some(id) => pairs
                            .into_iter()
                            .find(|(info, _)| info.id == id)
                            .ok_or_else(|| {
                                AppError::Voiceover(format!(
                                    "Selected microphone '{}' is no longer available",
                                    id
                                ))
                            })?,
                        None => pairs
                            .into_iter()
                            .find(|(info, _)| info.is_default)
                            .ok_or_else(|| {
                                AppError::Voiceover(
                                    "No microphone input device found. Connect a microphone and check OS audio permissions."
                                        .to_string(),
                                )
                            })?,
                    };

                    let supported = negotiate_pcm_input_config(&device)?;
                    let sample_format = supported.sample_format();
                    let stream_config: StreamConfig = supported.into();
                    let sample_rate = stream_config.sample_rate;
                    let channels = usize::from(stream_config.channels);

                    let sink = sink_factory(sample_rate, channels)?;
                    let stream =
                        build_stream_for_format(&device, sample_format, &stream_config, sink)?;
                    stream.play().map_err(|e| {
                        AppError::Voiceover(format!(
                            "Failed to start microphone capture (check OS microphone permission): {}",
                            e
                        ))
                    })?;

                    Ok((info.name, sample_rate, stream))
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
        let fatal_error = Arc::new(Mutex::new(None));
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);
        let sink = VoiceoverPcmSink::new(
            pcm_tx,
            1,
            Arc::clone(&aborted),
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
}
