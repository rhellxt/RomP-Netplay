//! Software H.264 (Constrained Baseline via OpenH264) and Opus (via opus1) encoders
//! for cross-platform WebRTC streaming to browsers and native RomP guests.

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
use tracing::info;

const KEYFRAME_INTERVAL_FRAMES: u32 = 120;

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
            Self::Low => std::time::Duration::from_millis(33),
            Self::Balanced | Self::High => std::time::Duration::from_millis(16),
        }
    }
}

/// 20 ms at 48 kHz = 960 stereo frames = 1920 interleaved `i16` samples.
pub const OPUS_FRAME_SAMPLES_PER_CHANNEL: usize = 960;
pub const OPUS_STEREO_FRAME_SAMPLES: usize = OPUS_FRAME_SAMPLES_PER_CHANNEL * 2;
pub const OPUS_SAMPLE_RATE: u32 = 48_000;

/// Encodes RGBA8888 game frames into Annex-B H.264 Constrained Baseline access units.
pub struct VideoEncoder {
    encoder: Option<Encoder>,
    quality: StreamQuality,
    width: usize,
    height: usize,
    yuv: YUVBuffer,
    scaled_rgba: Vec<u8>,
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
        Self {
            encoder: None,
            quality,
            width: 0,
            height: 0,
            yuv: YUVBuffer::new(0, 0),
            scaled_rgba: Vec::new(),
        }
    }

    pub fn quality(&self) -> StreamQuality {
        self.quality
    }

    /// Updates streaming quality live; re-initializes OpenH264 on the next frame with fresh SPS/PPS.
    pub fn set_quality(&mut self, quality: StreamQuality) {
        if self.quality != quality {
            self.quality = quality;
            self.encoder = None;
        }
    }

    /// Encodes one RGBA8888 frame. Automatically corrects pixel aspect ratio (matching the
    /// core's display `aspect` so EmulatorJS's `drawVideoToCanvas` never crops the frame),
    /// upscales small retro frames for sharper 4:2:0 chroma, caps at 720p, and re-initializes
    /// OpenH264 if output dimensions change.
    pub fn encode_rgba(
        &mut self,
        src_w: u32,
        src_h: u32,
        aspect: f32,
        rgba: &[u8],
        force_keyframe: bool,
    ) -> Result<Option<Bytes>> {
        let src_w = src_w as usize;
        let src_h = src_h as usize;
        if src_w < 16 || src_h < 16 || rgba.len() < src_w * src_h * 4 {
            return Ok(None);
        }

        let (max_w, max_h) = self.quality.max_dimensions();
        let (dst_w, dst_h) = target_dimensions(src_w, src_h, aspect, max_w, max_h);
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
                "Netplay H.264 encoder initialized"
            );
            self.encoder = Some(encoder);
            self.width = dst_w;
            self.height = dst_h;
            self.yuv = YUVBuffer::new(dst_w, dst_h);
        }

        if dst_w == src_w && dst_h == src_h {
            let src = RgbaSliceU8::new(&rgba[..dst_w * dst_h * 4], (dst_w, dst_h));
            self.yuv.read_rgba8(src);
        } else {
            resize_rgba_nearest(rgba, src_w, src_h, &mut self.scaled_rgba, dst_w, dst_h);
            let src = RgbaSliceU8::new(&self.scaled_rgba, (dst_w, dst_h));
            self.yuv.read_rgba8(src);
        }

        let encoder = self.encoder.as_mut().expect("encoder initialized above");
        if force_keyframe {
            encoder.force_intra_frame();
        }
        let bitstream = encoder
            .encode(&self.yuv)
            .map_err(|e| Error::Protocol(format!("encode H.264 frame: {e}")))?;
        let data = bitstream.to_vec();
        if data.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Bytes::from(data)))
        }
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
