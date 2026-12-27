//! H.264 (GPU hardware via `ffmpeg` NVENC / VA-API / AMF / QSV / MediaFoundation / VideoToolbox
//! with automatic OpenH264 CPU fallback) and Opus (via opus1) encoders for cross-platform WebRTC
//! streaming to browsers and native RomP guests.

use crate::error::{Error, Result};
use bytes::Bytes;
use openh264::decoder::{Decoder, DecoderConfig};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode,
    SpsPpsStrategy, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;
use opus1::{Application, Bitrate, Channels, OpusDecoder, OpusEncoder, SampleRate};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

const KEYFRAME_INTERVAL_FRAMES: u32 = 120;

/// `-g` of every GPU encoder. The pipe can't ask for a keyframe, so this is also how many frames a
/// new Guest may wait for one.
const HW_KEYFRAME_INTERVAL_FRAMES: u32 = 30;

/// How long `ffmpeg` and `nvidia-smi` may take to answer. A driver problem can hang them forever.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A GPU encoder that takes this long, and this many frames, without output has stopped working.
/// Both are needed: a paused game sends no frames.
const HW_STALL_TIMEOUT: Duration = Duration::from_secs(3);
const HW_STALL_FRAMES: u32 = 30;

/// Video streaming quality preset for the Netplay Host encoder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StreamQuality {
    /// 1 Mbps, up to 30 fps, max 960x540 (best for slower connections or low CPU).
    Low,
    /// 2 Mbps, up to 60 fps, max 1280x720 (default).
    #[default]
    Balanced,
    /// 4 Mbps, up to 60 fps, max 1280x720 (sharper 3D / fast-motion games).
    High,
}

impl StreamQuality {
    pub fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Low,
            2 => Self::High,
            _ => Self::Balanced,
        }
    }

    pub fn bitrate_bps(self) -> u32 {
        match self {
            Self::Low => 1_000_000,
            Self::Balanced => 2_000_000,
            Self::High => 4_000_000,
        }
    }

    pub fn max_fps(self) -> f32 {
        match self {
            Self::Low => 30.0,
            Self::Balanced | Self::High => 60.0,
        }
    }

    pub fn max_dimensions(self) -> (usize, usize) {
        match self {
            Self::Low => (960, 540),
            Self::Balanced | Self::High => (1280, 720),
        }
    }

    pub fn min_frame_interval(self) -> std::time::Duration {
        match self {
            Self::Low => std::time::Duration::from_millis(30),
            Self::Balanced | Self::High => std::time::Duration::from_millis(14),
        }
    }
}

/// 20 ms at 48 kHz = 960 stereo frames = 1920 interleaved `i16` samples.
pub const OPUS_FRAME_SAMPLES_PER_CHANNEL: usize = 960;
pub const OPUS_STEREO_FRAME_SAMPLES: usize = OPUS_FRAME_SAMPLES_PER_CHANNEL * 2;
pub const OPUS_SAMPLE_RATE: u32 = 48_000;

/// Describes the active H.264 video encoder on the Host (displayed in Host UI & Guest Stats).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderInfo {
    pub label: String,
    pub is_hardware: bool,
}

impl EncoderInfo {
    pub fn software() -> Self {
        Self {
            label: "CPU · OpenH264".to_owned(),
            is_hardware: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HwBackend {
    Nvenc,
    Vaapi,
    Amf,
    Qsv,
    MediaFoundation,
    VideoToolbox,
}

#[derive(Debug, Clone)]
struct DetectedHw {
    backend: HwBackend,
    info: EncoderInfo,
}

static FFMPEG_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);
static DETECTED_HW: Mutex<Option<Option<DetectedHw>>> = Mutex::new(None);

/// Registers an explicit `ffmpeg` executable path (e.g. RomP's downloaded `tools/ffmpeg.exe`)
/// and clears any cached hardware probe result so the next detection uses it.
pub fn set_ffmpeg_path(path: Option<PathBuf>) {
    *FFMPEG_OVERRIDE.lock().expect("ffmpeg path lock") = path;
    *DETECTED_HW.lock().expect("detected hw lock") = None;
}

/// Resolves the `ffmpeg` binary to run: explicit override -> beside current_exe -> `"ffmpeg"` in PATH.
fn resolve_ffmpeg_program() -> OsString {
    if let Some(p) = FFMPEG_OVERRIDE.lock().expect("ffmpeg path lock").clone() {
        if p.is_file() {
            return p.into_os_string();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return sibling.into_os_string();
        }
    }
    OsString::from("ffmpeg")
}

/// Returns `true` if `ffmpeg` can be executed (from RomP's tools folder, beside the binary, or PATH).
pub fn is_ffmpeg_available() -> bool {
    let mut cmd = Command::new(resolve_ffmpeg_program());
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_hidden_cmd(&mut cmd);
    output_within(&mut cmd, PROBE_TIMEOUT).is_some_and(|out| out.status.success())
}

/// Runs `cmd` to the end and returns its output, or kills it and returns `None` after `timeout`.
/// Only for commands that print little: the output is read after they exit, so more than a pipe
/// holds would count as a timeout.
fn output_within(cmd: &mut Command, timeout: Duration) -> Option<Output> {
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                warn!(program = ?cmd.get_program(), "Command took too long; stopping it");
                break;
            }
            Err(err) => {
                warn!(program = ?cmd.get_program(), error = %err, "Could not wait for command");
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Clears any cached probe result and immediately re-probes for a hardware H.264 encoder.
pub fn refresh_video_encoder() -> EncoderInfo {
    *DETECTED_HW.lock().expect("detected hw lock") = None;
    detect_video_encoder()
}

/// Probes the system once for a working hardware H.264 encoder via `ffmpeg` and returns
/// the detected encoder info (falling back to `CPU · OpenH264`).
///
/// The first call runs several processes: don't make it from the interface thread.
pub fn detect_video_encoder() -> EncoderInfo {
    match detect_hw_backend() {
        Some(hw) => hw.info,
        None => EncoderInfo::software(),
    }
}

fn detect_hw_backend() -> Option<DetectedHw> {
    let mut guard = DETECTED_HW.lock().expect("detected hw lock");
    if let Some(cached) = guard.as_ref() {
        return cached.clone();
    }
    let probed = probe_hw_backend();
    *guard = Some(probed.clone());
    probed
}

fn configure_hidden_cmd(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

fn query_nvidia_gpu_name() -> Option<String> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args(["--query-gpu=name", "--format=csv,noheader"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_hidden_cmd(&mut cmd);
    let out = output_within(&mut cmd, PROBE_TIMEOUT)?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_owned();
    (!name.is_empty()).then_some(name)
}

fn probe_hw_backend() -> Option<DetectedHw> {
    if std::env::var_os("ROMP_NETPLAY_DISABLE_HW").is_some() {
        return None;
    }
    let candidates: &[HwBackend] = if cfg!(target_os = "linux") {
        &[HwBackend::Nvenc, HwBackend::Vaapi, HwBackend::Qsv]
    } else if cfg!(target_os = "windows") {
        &[
            HwBackend::Nvenc,
            HwBackend::Amf,
            HwBackend::Qsv,
            HwBackend::MediaFoundation,
        ]
    } else if cfg!(target_os = "macos") {
        &[HwBackend::VideoToolbox]
    } else {
        &[]
    };

    for &backend in candidates {
        if probe_single_backend(backend) {
            let label = match backend {
                HwBackend::Nvenc => match query_nvidia_gpu_name() {
                    Some(gpu) => format!("GPU · NVENC ({gpu})"),
                    None => "GPU · NVENC".to_owned(),
                },
                HwBackend::Vaapi => "GPU · VA-API".to_owned(),
                HwBackend::Amf => "GPU · AMD AMF".to_owned(),
                HwBackend::Qsv => "GPU · Intel QSV".to_owned(),
                HwBackend::MediaFoundation => "GPU · MediaFoundation".to_owned(),
                HwBackend::VideoToolbox => "GPU · VideoToolbox".to_owned(),
            };
            info!(encoder = %label, "Detected hardware H.264 encoder for Netplay");
            return Some(DetectedHw {
                backend,
                info: EncoderInfo {
                    label,
                    is_hardware: true,
                },
            });
        }
    }
    info!("No hardware H.264 encoder available; using CPU · OpenH264");
    None
}

fn probe_single_backend(backend: HwBackend) -> bool {
    let mut cmd = Command::new(resolve_ffmpeg_program());
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if backend == HwBackend::Vaapi {
        cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
    }
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x144:r=30:d=0.04",
        "-frames:v",
        "1",
    ]);
    append_backend_args(&mut cmd, backend, StreamQuality::Balanced);
    cmd.args(["-f", "h264", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_hidden_cmd(&mut cmd);
    output_within(&mut cmd, PROBE_TIMEOUT)
        .is_some_and(|out| out.status.success() && out.stdout.len() > 8)
}

fn append_backend_args(cmd: &mut Command, backend: HwBackend, quality: StreamQuality) {
    let kbps = format!("{}k", quality.bitrate_bps() / 1000);
    let buf = format!("{}k", (quality.bitrate_bps() / 2000).max(500));
    let gop = HW_KEYFRAME_INTERVAL_FRAMES.to_string();
    match backend {
        HwBackend::Nvenc => {
            cmd.args([
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p1",
                "-tune",
                "ull",
                "-rc",
                "vbr",
                "-b:v",
                &kbps,
                "-maxrate",
                &kbps,
                "-bufsize",
                &buf,
                "-zerolatency",
                "1",
                "-delay",
                "0",
                "-rc-lookahead",
                "0",
                "-aud",
                "1",
                "-profile:v",
                "baseline",
                "-bf",
                "0",
                "-g",
                &gop,
                "-forced-idr",
                "1",
            ]);
        }
        HwBackend::Vaapi => {
            cmd.args([
                "-vf",
                "format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-b:v",
                &kbps,
                "-maxrate",
                &kbps,
                "-bufsize",
                &buf,
                "-profile:v",
                "constrained_baseline",
                "-bf",
                "0",
                "-g",
                &gop,
            ]);
        }
        HwBackend::Amf => {
            cmd.args([
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "h264_amf",
                "-usage",
                "ultralowlatency",
                "-rc",
                "cbr",
                "-b:v",
                &kbps,
                "-maxrate",
                &kbps,
                "-bufsize",
                &buf,
                "-profile:v",
                "constrained_baseline",
                "-bf",
                "0",
                "-g",
                &gop,
            ]);
        }
        HwBackend::Qsv => {
            cmd.args([
                "-pix_fmt",
                "nv12",
                "-c:v",
                "h264_qsv",
                "-preset",
                "veryfast",
                "-low_power",
                "1",
                "-b:v",
                &kbps,
                "-maxrate",
                &kbps,
                "-bufsize",
                &buf,
                "-profile:v",
                "baseline",
                "-bf",
                "0",
                "-g",
                &gop,
            ]);
        }
        HwBackend::MediaFoundation => {
            cmd.args([
                "-pix_fmt",
                "nv12",
                "-c:v",
                "h264_mf",
                "-rate_control",
                "cbr",
                "-b:v",
                &kbps,
                "-profile:v",
                "baseline",
                "-g",
                &gop,
            ]);
        }
        HwBackend::VideoToolbox => {
            cmd.args([
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "h264_videotoolbox",
                "-realtime",
                "1",
                "-allow_sw",
                "0",
                "-b:v",
                &kbps,
                "-maxrate",
                &kbps,
                "-bufsize",
                &buf,
                "-profile:v",
                "baseline",
                "-bf",
                "0",
                "-g",
                &gop,
            ]);
        }
    }
}

struct FfmpegHwPipe {
    child: Child,
    /// Frames for the thread that writes them. `ffmpeg` can stop reading, and a blocked write here
    /// would freeze the video with no way back.
    frames: mpsc::SyncSender<Vec<u8>>,
    /// Buffers the writer is done with, to use again.
    spare: mpsc::Receiver<Vec<u8>>,
    rx: mpsc::Receiver<Bytes>,
    frames_written: u64,
    last_output: Instant,
    frames_since_output: u32,
    stall_timeout: Duration,
}

impl FfmpegHwPipe {
    fn spawn(
        backend: HwBackend,
        width: usize,
        height: usize,
        quality: StreamQuality,
    ) -> Result<Self> {
        let size = format!("{width}x{height}");
        let fps = format!("{}", quality.max_fps() as u32);
        let mut cmd = Command::new(resolve_ffmpeg_program());
        cmd.args(["-hide_banner", "-loglevel", "error"]);
        if backend == HwBackend::Vaapi {
            cmd.args(["-vaapi_device", "/dev/dri/renderD128"]);
        }
        cmd.args([
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &size,
            "-r",
            &fps,
            "-i",
            "pipe:0",
        ]);
        append_backend_args(&mut cmd, backend, quality);
        if backend != HwBackend::Nvenc {
            cmd.args(["-bsf:v", "h264_metadata=aud=insert"]);
        }
        cmd.args([
            "-avioflags",
            "direct",
            "-flush_packets",
            "1",
            "-f",
            "h264",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        configure_hidden_cmd(&mut cmd);
        Self::from_command(cmd, HW_STALL_TIMEOUT)
    }

    /// Starts an encoder that reads raw frames from its input and writes H.264 to its output.
    fn from_command(mut cmd: Command, stall_timeout: Duration) -> Result<Self> {
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::Protocol(format!("spawn ffmpeg hw encoder: {e}")))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Protocol("ffmpeg stdin unavailable".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Protocol("ffmpeg stdout unavailable".into()))?;

        // Unbounded channel so the stdout reader NEVER blocks (preventing any stdin/stdout pipe deadlock).
        let (tx, rx) = mpsc::channel::<Bytes>();
        std::thread::Builder::new()
            .name("romp-netplay-hw-read".into())
            .spawn(move || {
                let mut buf = [0u8; 65536];
                let mut acc = Vec::<u8>::with_capacity(131072);
                while let Ok(n) = stdout.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    acc.extend_from_slice(&buf[..n]);
                    // Each frame begins with an Access Unit Delimiter (00 00 00 01 09).
                    // Emit every complete AU delimited by the start of the next AU,
                    // stripping AUD (9), SEI (6), and Filler (12) so WebRTC receives
                    // pure SPS/PPS/IDR/P-slice NAL units identical to OpenH264.
                    while let Some(next_au) = find_next_aud(&acc, 1) {
                        let cleaned = strip_non_video_nals(&acc[..next_au]);
                        acc.drain(..next_au);
                        if !cleaned.is_empty() && tx.send(Bytes::from(cleaned)).is_err() {
                            return;
                        }
                    }
                }
                if !acc.is_empty() {
                    let cleaned = strip_non_video_nals(&acc);
                    if !cleaned.is_empty() {
                        let _ = tx.send(Bytes::from(cleaned));
                    }
                }
            })
            .map_err(|e| Error::Protocol(format!("start ffmpeg reader thread: {e}")))?;

        let (frames, frames_rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (spare_tx, spare) = mpsc::channel();
        std::thread::Builder::new()
            .name("romp-netplay-hw-write".into())
            .spawn(move || {
                while let Ok(frame) = frames_rx.recv() {
                    if stdin
                        .write_all(&frame)
                        .and_then(|()| stdin.flush())
                        .is_err()
                    {
                        return;
                    }
                    let _ = spare_tx.send(frame);
                }
            })
            .map_err(|e| Error::Protocol(format!("start ffmpeg writer thread: {e}")))?;

        Ok(Self {
            child,
            frames,
            spare,
            rx,
            frames_written: 0,
            last_output: Instant::now(),
            frames_since_output: 0,
            stall_timeout,
        })
    }

    fn encode_rgba(&mut self, rgba: &[u8], out: &mut Vec<Bytes>) -> Result<()> {
        let mut frame = self.spare.try_recv().unwrap_or_default();
        frame.clear();
        frame.extend_from_slice(rgba);
        match self.frames.try_send(frame) {
            // A full queue means the encoder is behind: skip this frame, as the next one is newer.
            Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(Error::Protocol("ffmpeg closed its input".into()));
            }
        }
        self.frames_since_output = self.frames_since_output.saturating_add(1);
        self.frames_written += 1;

        // Wait briefly for the next encoded AU, then drain ALL ready AUs in order
        // (never dropping intermediate P-frames).
        let wait = if self.frames_written <= 4 {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(4)
        };
        match self.rx.recv_timeout(wait) {
            Ok(au) => {
                out.push(au);
                while let Ok(more) = self.rx.try_recv() {
                    out.push(more);
                }
                self.last_output = Instant::now();
                self.frames_since_output = 0;
                Ok(())
            }
            Err(mpsc::RecvTimeoutError::Timeout)
                if self.frames_since_output >= HW_STALL_FRAMES
                    && self.last_output.elapsed() >= self.stall_timeout =>
            {
                Err(Error::Protocol("ffmpeg stopped producing video".into()))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::Protocol("ffmpeg hw encoder exited".into()))
            }
        }
    }
}

impl Drop for FfmpegHwPipe {
    fn drop(&mut self) {
        // This also ends both threads: their pipes break.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Finds the byte offset of the next H.264 Access Unit Delimiter (`00 00 00 01 09` or `00 00 01 09`)
/// starting at `from`.
fn find_next_aud(data: &[u8], from: usize) -> Option<usize> {
    if data.len() < from + 4 {
        return None;
    }
    let mut i = from;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if i + 4 < data.len()
                && data[i + 2] == 0
                && data[i + 3] == 1
                && (data[i + 4] & 0x1F) == 9
            {
                return Some(i);
            }
            if data[i + 2] == 1 && (data[i + 3] & 0x1F) == 9 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Keeps only essential H.264 NAL units (`SPS=7`, `PPS=8`, `IDR=5`, `Slice=1`) from an Annex-B
/// access unit, stripping `AUD=9`, `SEI=6`, and `Filler=12` that some WebRTC RTP depacketizers
/// mishandle or waste bandwidth on.
fn strip_non_video_nals(au: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(au.len());
    let mut starts: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 {
            if i + 4 < au.len() && au[i + 2] == 0 && au[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
            if au[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    for (idx, &(pos, sc_len)) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).map(|&(p, _)| p).unwrap_or(au.len());
        let nal_start = pos + sc_len;
        if nal_start >= end {
            continue;
        }
        let nal_type = au[nal_start] & 0x1F;
        if matches!(nal_type, 1 | 5 | 7 | 8) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&au[nal_start..end]);
        }
    }
    out
}

/// Encodes RGBA8888 game frames into Annex-B H.264 Constrained Baseline access units,
/// automatically preferring a GPU hardware encoder (`ffmpeg`) with seamless OpenH264 CPU fallback.
pub struct VideoEncoder {
    hw: Option<FfmpegHwPipe>,
    hw_failed: bool,
    encoder: Option<Encoder>,
    quality: StreamQuality,
    width: usize,
    height: usize,
    yuv: YUVBuffer,
    scaled_rgba: Vec<u8>,
    active_info: EncoderInfo,
}

impl Default for VideoEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoEncoder {
    pub fn new() -> Self {
        Self::with_quality(StreamQuality::Balanced)
    }

    pub fn with_quality(quality: StreamQuality) -> Self {
        let active_info = detect_video_encoder();
        Self {
            hw: None,
            hw_failed: !active_info.is_hardware,
            encoder: None,
            quality,
            width: 0,
            height: 0,
            yuv: YUVBuffer::new(0, 0),
            scaled_rgba: Vec::new(),
            active_info,
        }
    }

    pub fn active_encoder_info(&self) -> EncoderInfo {
        self.active_info.clone()
    }

    pub fn quality(&self) -> StreamQuality {
        self.quality
    }

    /// How many times a still image has to be encoded for a new Guest to see it: `ffmpeg` can't be
    /// asked for a keyframe, and only delivers a frame once the next one arrives.
    pub fn frames_to_keyframe(&self) -> u32 {
        if self.hw.is_some() {
            HW_KEYFRAME_INTERVAL_FRAMES + 2
        } else {
            1
        }
    }

    /// Updates streaming quality live; re-initializes the active encoder on the next frame.
    pub fn set_quality(&mut self, quality: StreamQuality) {
        if self.quality != quality {
            self.quality = quality;
            self.hw = None;
            self.encoder = None;
        }
    }

    /// Encodes one RGBA8888 frame and appends all newly available Annex-B H.264 access units
    /// to `out` (in strict decode order, never dropping intermediate P-frames).
    pub fn encode_rgba_batch(
        &mut self,
        src_w: u32,
        src_h: u32,
        aspect: f32,
        rgba: &[u8],
        force_keyframe: bool,
        out: &mut Vec<Bytes>,
    ) -> Result<()> {
        let src_w = src_w as usize;
        let src_h = src_h as usize;
        if src_w < 16 || src_h < 16 || rgba.len() < src_w * src_h * 4 {
            return Ok(());
        }

        let (max_w, max_h) = self.quality.max_dimensions();
        let (dst_w, dst_h) = target_dimensions(src_w, src_h, aspect, max_w, max_h);

        let frame_rgba: &[u8] = if dst_w == src_w && dst_h == src_h {
            &rgba[..dst_w * dst_h * 4]
        } else {
            resize_rgba_nearest(rgba, src_w, src_h, &mut self.scaled_rgba, dst_w, dst_h);
            &self.scaled_rgba
        };

        // Try GPU hardware encoder first (if available and healthy).
        if !self.hw_failed {
            if let Some(detected) = detect_hw_backend() {
                if dst_w != self.width || dst_h != self.height || self.hw.is_none() {
                    self.hw = None;
                    match FfmpegHwPipe::spawn(detected.backend, dst_w, dst_h, self.quality) {
                        Ok(pipe) => {
                            info!(
                                encoder = %detected.info.label,
                                dst_w,
                                dst_h,
                                "Netplay GPU H.264 encoder initialized"
                            );
                            self.hw = Some(pipe);
                            self.width = dst_w;
                            self.height = dst_h;
                            self.active_info = detected.info.clone();
                        }
                        Err(err) => {
                            warn!("GPU H.264 encoder failed to start ({err}); falling back to CPU · OpenH264");
                            self.hw_failed = true;
                            self.active_info = EncoderInfo::software();
                        }
                    }
                }
                if let Some(pipe) = self.hw.as_mut() {
                    match pipe.encode_rgba(frame_rgba, out) {
                        Ok(()) => return Ok(()),
                        Err(err) => {
                            warn!(
                                "GPU H.264 encoder error ({err}); falling back to CPU · OpenH264"
                            );
                            self.hw = None;
                            self.hw_failed = true;
                            self.active_info = EncoderInfo::software();
                        }
                    }
                }
            }
        }

        // Software fallback: OpenH264 (CPU).
        if dst_w != self.width || dst_h != self.height || self.encoder.is_none() {
            let config = EncoderConfig::new()
                .bitrate(BitRate::from_bps(self.quality.bitrate_bps()))
                .max_frame_rate(FrameRate::from_hz(self.quality.max_fps()))
                .rate_control_mode(RateControlMode::Bitrate)
                .skip_frames(true)
                .usage_type(UsageType::CameraVideoRealTime)
                .complexity(Complexity::Low)
                .sps_pps_strategy(SpsPpsStrategy::ConstantId)
                .intra_frame_period(IntraFramePeriod::from_num_frames(KEYFRAME_INTERVAL_FRAMES))
                .debug(false);
            let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
                .map_err(|e| Error::Protocol(format!("init H.264 encoder: {e}")))?;
            info!(
                src_w,
                src_h,
                core_aspect = aspect,
                dst_w,
                dst_h,
                "Netplay CPU H.264 encoder (OpenH264) initialized"
            );
            self.encoder = Some(encoder);
            self.width = dst_w;
            self.height = dst_h;
            self.yuv = YUVBuffer::new(dst_w, dst_h);
            self.active_info = EncoderInfo::software();
        }

        let src = RgbaSliceU8::new(frame_rgba, (dst_w, dst_h));
        self.yuv.read_rgba8(src);

        let encoder = self.encoder.as_mut().expect("encoder initialized above");
        if force_keyframe {
            encoder.force_intra_frame();
        }
        let bitstream = encoder
            .encode(&self.yuv)
            .map_err(|e| Error::Protocol(format!("encode H.264 frame: {e}")))?;
        let data = bitstream.to_vec();
        if !data.is_empty() {
            out.push(Bytes::from(data));
        }
        Ok(())
    }

    /// Convenience single-frame wrapper (used in unit tests).
    pub fn encode_rgba(
        &mut self,
        src_w: u32,
        src_h: u32,
        aspect: f32,
        rgba: &[u8],
        force_keyframe: bool,
    ) -> Result<Option<Bytes>> {
        let mut out = Vec::with_capacity(2);
        self.encode_rgba_batch(src_w, src_h, aspect, rgba, force_keyframe, &mut out)?;
        Ok(out.into_iter().next())
    }
}

/// Computes even target dimensions matching the core's display aspect ratio (so browsers and
/// EmulatorJS `drawVideoToCanvas` do not crop non-square-pixel consoles like SNES 256x224 @ 4:3),
/// upscaling small retro frames by 2x vertically for sharper 4:2:0 chroma and capping at 1280x720.
fn target_dimensions(
    src_w: usize,
    src_h: usize,
    aspect: f32,
    max_w: usize,
    max_h: usize,
) -> (usize, usize) {
    let mut display_aspect = if aspect.is_finite() && (0.25..=4.0).contains(&aspect) {
        f64::from(aspect)
    } else {
        src_w as f64 / src_h as f64
    };
    // EmulatorJS netplay.js defaults nativeAspect to 4:3 (1.3333) and crops incoming video
    // narrower than 1.2833 from the bottom. Retro TV cores (e.g. Snes9x 8:7 = 1.143 or ~1.27
    // with overscan) fall below that threshold, so snap near-4:3 landscape frames to exact 4:3.
    if (1.0..=1.38).contains(&display_aspect) {
        display_aspect = 4.0 / 3.0;
    }

    let mut h = if src_h < 360 { src_h * 2 } else { src_h };
    let mut w = (h as f64 * display_aspect).round() as usize;

    if w > max_w || h > max_h {
        let scale_w = max_w as f64 / w as f64;
        let scale_h = max_h as f64 / h as f64;
        let scale = scale_w.min(scale_h);
        w = ((w as f64 * scale).round() as usize).max(16);
        h = ((h as f64 * scale).round() as usize).max(16);
    }
    // YUV420 requires even width and height (minimum 16x16).
    let w = (w & !1).max(16);
    let h = (h & !1).max(16);
    (w, h)
}

fn resize_rgba_nearest(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst: &mut Vec<u8>,
    dst_w: usize,
    dst_h: usize,
) {
    dst.resize(dst_w * dst_h * 4, 0);
    for y in 0..dst_h {
        let sy = y * src_h / dst_h;
        let src_row = sy * src_w * 4;
        let dst_row = y * dst_w * 4;
        for x in 0..dst_w {
            let sx = x * src_w / dst_w;
            let s = src_row + sx * 4;
            let d = dst_row + x * 4;
            dst[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

/// Buffers interleaved 48 kHz stereo `i16` PCM samples and encodes 20 ms Opus packets.
pub struct AudioEncoder {
    encoder: OpusEncoder,
    pending: Vec<i16>,
    packet_buf: [u8; 1500],
}

impl AudioEncoder {
    pub fn new() -> Result<Self> {
        let mut encoder = OpusEncoder::new(
            SampleRate::Hz48000,
            Channels::Stereo,
            Application::RestrictedLowDelay,
        )
        .map_err(|e| Error::Protocol(format!("init Opus encoder: {e}")))?;
        if let Some(bps) = std::num::NonZeroU32::new(128_000) {
            encoder.set_bitrate(Bitrate::BitsPerSecond(bps));
        }
        Ok(Self {
            encoder,
            pending: Vec::with_capacity(OPUS_STEREO_FRAME_SAMPLES * 4),
            packet_buf: [0u8; 1500],
        })
    }

    /// Pushes interleaved 48 kHz stereo `i16` samples and appends any encoded 20 ms Opus packets to `out`.
    pub fn push_pcm(&mut self, samples: &[i16], out: &mut Vec<Bytes>) -> Result<()> {
        self.pending.extend_from_slice(samples);
        let mut consumed = 0;
        while self.pending.len() - consumed >= OPUS_STEREO_FRAME_SAMPLES {
            let chunk = &self.pending[consumed..consumed + OPUS_STEREO_FRAME_SAMPLES];
            let len = self
                .encoder
                .encode_i16(chunk, OPUS_FRAME_SAMPLES_PER_CHANNEL, &mut self.packet_buf)
                .map_err(|e| Error::Protocol(format!("encode Opus frame: {e}")))?;
            if len > 0 {
                out.push(Bytes::copy_from_slice(&self.packet_buf[..len]));
            }
            consumed += OPUS_STEREO_FRAME_SAMPLES;
        }
        if consumed > 0 {
            self.pending.drain(..consumed);
        }
        Ok(())
    }
}

/// Decoded RGBA8888 video frame ready for display in `romp-app`.
#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decodes Annex-B H.264 access units (from WebRTC RTP) into RGBA8888 frames.
pub struct VideoDecoder {
    decoder: Decoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self> {
        let config = DecoderConfig::new().debug(false);
        let decoder = Decoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| Error::Protocol(format!("init H.264 decoder: {e}")))?;
        Ok(Self { decoder })
    }

    /// Decodes one Annex-B H.264 access unit. Returns `Ok(None)` if OpenH264 needs more
    /// NAL units (e.g., SPS/PPS before the first IDR slice).
    pub fn decode_annex_b(&mut self, annex_b: &[u8]) -> Result<Option<DecodedVideoFrame>> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        let Some(yuv) = self
            .decoder
            .decode(annex_b)
            .map_err(|e| Error::Protocol(format!("decode H.264 frame: {e}")))?
        else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let mut rgba = vec![0u8; w * h * 4];
        yuv.write_rgba8(&mut rgba);
        Ok(Some(DecodedVideoFrame {
            width: w as u32,
            height: h as u32,
            rgba,
        }))
    }
}

/// Decodes incoming 48 kHz stereo Opus RTP payloads into interleaved `i16` PCM.
pub struct AudioDecoder {
    decoder: OpusDecoder,
    /// Maximum Opus frame is 120 ms = 5760 samples/channel = 11520 stereo `i16` samples.
    pcm_buf: Vec<i16>,
}

impl AudioDecoder {
    pub fn new() -> Result<Self> {
        let decoder = OpusDecoder::new(SampleRate::Hz48000, Channels::Stereo)
            .map_err(|e| Error::Protocol(format!("init Opus decoder: {e}")))?;
        Ok(Self {
            decoder,
            pcm_buf: vec![0i16; 5760 * 2],
        })
    }

    /// Decodes one Opus packet into interleaved 48 kHz stereo `i16` samples.
    pub fn decode_packet(&mut self, packet: &[u8]) -> Result<&[i16]> {
        let samples_per_channel = self
            .decoder
            .decode_i16(packet, 5760, &mut self.pcm_buf)
            .map_err(|e| Error::Protocol(format!("decode Opus packet: {e}")))?;
        Ok(&self.pcm_buf[..samples_per_channel * 2])
    }
}

/// Encodes 48 kHz mono `i16` microphone samples into 20 ms VoIP Opus packets (~24 kbps).
pub struct VoiceEncoder {
    encoder: OpusEncoder,
    packet_buf: [u8; 1024],
}

impl VoiceEncoder {
    pub fn new() -> Result<Self> {
        let mut encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
            .map_err(|e| Error::Protocol(format!("init Opus voice encoder: {e}")))?;
        if let Some(bps) = std::num::NonZeroU32::new(24_000) {
            encoder.set_bitrate(Bitrate::BitsPerSecond(bps));
        }
        Ok(Self {
            encoder,
            packet_buf: [0u8; 1024],
        })
    }

    /// Encodes `OPUS_FRAME_SAMPLES_PER_CHANNEL` (960) mono 48 kHz `i16` samples into one Opus packet.
    pub fn encode_mono_20ms(&mut self, pcm: &[i16]) -> Result<Vec<u8>> {
        if pcm.len() < OPUS_FRAME_SAMPLES_PER_CHANNEL {
            return Ok(Vec::new());
        }
        let len = self
            .encoder
            .encode_i16(
                &pcm[..OPUS_FRAME_SAMPLES_PER_CHANNEL],
                OPUS_FRAME_SAMPLES_PER_CHANNEL,
                &mut self.packet_buf,
            )
            .map_err(|e| Error::Protocol(format!("encode Opus voice frame: {e}")))?;
        Ok(self.packet_buf[..len].to_vec())
    }
}

/// Decodes 20 ms VoIP Opus packets into 48 kHz mono `i16` samples.
pub struct VoiceDecoder {
    decoder: OpusDecoder,
}

impl VoiceDecoder {
    pub fn new() -> Result<Self> {
        let decoder = OpusDecoder::new(SampleRate::Hz48000, Channels::Mono)
            .map_err(|e| Error::Protocol(format!("init Opus voice decoder: {e}")))?;
        Ok(Self { decoder })
    }

    pub fn decode_mono(&mut self, opus: &[u8]) -> Result<Vec<i16>> {
        let mut out = vec![0i16; 5760];
        let samples = self
            .decoder
            .decode_i16(opus, 5760, &mut out)
            .map_err(|e| Error::Protocol(format!("decode Opus voice frame: {e}")))?;
        out.truncate(samples);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_snes_rgba_frame_to_h264_annex_b() {
        let mut enc = VideoEncoder::new();
        let mut rgba = vec![0u8; 256 * 224 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [64, 128, 220, 255];
        }
        let encoded = enc
            .encode_rgba(256, 224, 4.0 / 3.0, &rgba, true)
            .unwrap()
            .unwrap();
        assert!(encoded.len() > 16);
        assert!(encoded.starts_with(&[0, 0, 0, 1]) || encoded.starts_with(&[0, 0, 1]));
    }

    #[test]
    fn encodes_48khz_stereo_pcm_into_20ms_opus_packets() {
        let mut enc = AudioEncoder::new().unwrap();
        let pcm = vec![0i16; OPUS_STEREO_FRAME_SAMPLES * 2 + 100];
        let mut packets = Vec::new();
        enc.push_pcm(&pcm, &mut packets).unwrap();
        assert_eq!(packets.len(), 2);
        assert!(packets.iter().all(|p| !p.is_empty()));
    }

    #[test]
    fn matches_display_aspect_for_non_square_retro_frames() {
        // SNES 256x224 whether reporting 8:7 (1.143), ~1.27 overscan, or 4:3 -> exact 4:3 (~596x448).
        for aspect in [8.0 / 7.0, 1.2736, 4.0 / 3.0] {
            let (w, h) = target_dimensions(256, 224, aspect, 1280, 720);
            assert_eq!((w, h), (596, 448));
            assert!(((w as f64 / h as f64) - (4.0 / 3.0)).abs() < 0.01);
        }

        // PS1/Genesis 320x240 @ 4:3 -> 640x480.
        assert_eq!(
            target_dimensions(320, 240, 4.0 / 3.0, 1280, 720),
            (640, 480)
        );

        // GBA 240x160 @ 3:2 stays 3:2.
        assert_eq!(target_dimensions(240, 160, 1.5, 1280, 720), (480, 320));

        // 1080p 16:9 -> capped to 1280x720.
        assert_eq!(
            target_dimensions(1920, 1080, 16.0 / 9.0, 1280, 720),
            (1280, 720)
        );
    }

    #[test]
    fn roundtrips_h264_encode_decode() {
        let mut enc = VideoEncoder::new();
        let mut dec = VideoDecoder::new().unwrap();
        let mut rgba = vec![0u8; 320 * 240 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [40, 160, 220, 255];
        }
        let encoded = enc
            .encode_rgba(320, 240, 4.0 / 3.0, &rgba, true)
            .unwrap()
            .unwrap();
        let decoded = dec.decode_annex_b(&encoded).unwrap().unwrap();
        assert_eq!((decoded.width, decoded.height), (640, 480));
        assert_eq!(decoded.rgba.len(), 640 * 480 * 4);
    }

    #[cfg(unix)]
    fn fake_encoder(script: &str, stall: Duration) -> FfmpegHwPipe {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        FfmpegHwPipe::from_command(cmd, stall).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_gpu_encoder_is_an_error_instead_of_a_freeze() {
        // One never reads its input, the other reads it and says nothing.
        for script in ["exec sleep 60", "cat >/dev/null; true"] {
            let mut pipe = fake_encoder(script, Duration::from_millis(200));
            let frame = vec![0u8; 640 * 480 * 4];
            let start = Instant::now();
            let mut out = Vec::new();
            while pipe.encode_rgba(&frame, &mut out).is_ok() {
                assert!(start.elapsed() < Duration::from_secs(10), "{script}");
            }
            assert!(out.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_pause_is_not_a_hung_encoder() {
        let mut pipe = fake_encoder("cat >/dev/null; true", Duration::from_millis(50));
        let mut out = Vec::new();
        pipe.encode_rgba(&[0; 64], &mut out).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        pipe.encode_rgba(&[0; 64], &mut out).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_probe_that_hangs_is_stopped() {
        let start = Instant::now();
        let mut cmd = Command::new("sleep");
        cmd.arg("60").stdout(Stdio::piped());
        assert!(output_within(&mut cmd, Duration::from_millis(100)).is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn roundtrips_opus_encode_decode() {
        let mut enc = AudioEncoder::new().unwrap();
        let mut dec = AudioDecoder::new().unwrap();
        let pcm = vec![1200i16; OPUS_STEREO_FRAME_SAMPLES];
        let mut packets = Vec::new();
        enc.push_pcm(&pcm, &mut packets).unwrap();
        assert_eq!(packets.len(), 1);
        let decoded = dec.decode_packet(&packets[0]).unwrap();
        assert_eq!(decoded.len(), OPUS_STEREO_FRAME_SAMPLES);
    }
}
