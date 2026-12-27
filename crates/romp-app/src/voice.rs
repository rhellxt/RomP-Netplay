//! Low-latency SDL3 microphone capture + Opus voice chat engine for RomP Netplay.
//!
//! Features:
//! - Lists all OS recording devices via SDL3 (`SDL_GetAudioRecordingDevices`)
//! - Starts muted by default until the player enables their microphone
//! - Adjustable Mic Volume / Gain (`20%–150%`) and Noise Gate (`Low / Medium / High`) with hangover
//! - Dedicated per-player Opus decoders + mono 48 kHz SDL3 playback stream
//! - Discord-style speaking tracker (fades out ~450 ms after a player stops speaking)

use romp_netplay::{VoiceDecoder, VoiceEncoder, OPUS_FRAME_SAMPLES_PER_CHANNEL};
use sdl3_sys::audio::{
    SDL_AudioDeviceID, SDL_AudioFormat, SDL_AudioSpec, SDL_AudioStream, SDL_ClearAudioStream,
    SDL_DestroyAudioStream, SDL_GetAudioDeviceName, SDL_GetAudioRecordingDevices,
    SDL_GetAudioStreamAvailable, SDL_GetAudioStreamData, SDL_GetAudioStreamQueued,
    SDL_OpenAudioDeviceStream, SDL_PutAudioStreamData, SDL_ResumeAudioStreamDevice,
    SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK, SDL_AUDIO_DEVICE_DEFAULT_RECORDING,
};
use sdl3_sys::init::{SDL_InitSubSystem, SDL_INIT_AUDIO};
use sdl3_sys::stdinc::SDL_free;
use std::collections::HashMap;
use std::ffi::CStr;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

const VOICE_HANGOVER: Duration = Duration::from_millis(350);
const SPEAKING_OVERLAY_TTL: Duration = Duration::from_millis(450);
/// Speaker numbers come from the network; no room has this many.
const MAX_SPEAKERS: u8 = 8;
/// The most a voice may be behind before what is waiting is dropped.
const MAX_VOICE_DELAY_MS: usize = 200;

/// Adds 48 kHz audio to a playback stream. If more than `max_delay_ms` is waiting, as after a
/// network hiccup, that is dropped: SDL never catches up by itself, so the delay would stay.
///
/// # Safety
///
/// `stream` must be a live SDL stream that takes interleaved `i16` samples of `channels` channels.
pub unsafe fn play_without_delay(
    stream: *mut SDL_AudioStream,
    samples: &[i16],
    channels: usize,
    max_delay_ms: usize,
) {
    let Ok(bytes) = i32::try_from(std::mem::size_of_val(samples)) else {
        return;
    };
    let max_bytes = 48 * max_delay_ms * channels * std::mem::size_of::<i16>();
    let waiting = unsafe { SDL_GetAudioStreamQueued(stream) };
    if usize::try_from(waiting).is_ok_and(|waiting| waiting > max_bytes) {
        debug!(waiting, "Dropping late audio");
        unsafe { SDL_ClearAudioStream(stream) };
    }
    unsafe { SDL_PutAudioStreamData(stream, samples.as_ptr().cast(), bytes) };
}

#[derive(Debug, Clone)]
pub struct MicDevice {
    /// `0` means system default recording device.
    pub id: u32,
    pub name: String,
}

/// Lists `"System default"` followed by all recording devices detected by SDL3.
pub fn list_microphones() -> Vec<MicDevice> {
    let mut out = vec![MicDevice {
        id: 0,
        name: "System default".to_owned(),
    }];
    unsafe {
        if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
            return out;
        }
        let mut count: i32 = 0;
        let ptr = SDL_GetAudioRecordingDevices(&mut count);
        if ptr.is_null() || count <= 0 {
            if !ptr.is_null() {
                SDL_free(ptr.cast());
            }
            return out;
        }
        let ids = std::slice::from_raw_parts(ptr, count as usize);
        for &dev_id in ids {
            let name_ptr = SDL_GetAudioDeviceName(dev_id);
            let name = if name_ptr.is_null() {
                format!("Microphone #{}", u32::from(dev_id))
            } else {
                CStr::from_ptr(name_ptr).to_string_lossy().into_owned()
            };
            out.push(MicDevice {
                id: u32::from(dev_id),
                name,
            });
        }
        SDL_free(ptr.cast());
    }
    out
}

pub struct VoiceEngine {
    enabled: bool,
    mic_id: u32,
    gain_pct: u16,
    gate_level: u8,
    capture: Option<*mut SDL_AudioStream>,
    /// One stream per speaker: SDL plays streams together, but one stream's audio in sequence.
    playback: HashMap<u8, *mut SDL_AudioStream>,
    encoder: Option<VoiceEncoder>,
    decoders: HashMap<u8, VoiceDecoder>,
    pcm_buf: Vec<i16>,
    last_voice_above_gate: Option<Instant>,
    speaking: HashMap<u8, (String, Instant)>,
}

impl Default for VoiceEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceEngine {
    pub fn new() -> Self {
        Self {
            enabled: false,
            mic_id: 0,
            gain_pct: 100,
            gate_level: 1,
            capture: None,
            playback: HashMap::new(),
            encoder: None,
            decoders: HashMap::new(),
            pcm_buf: vec![0i16; OPUS_FRAME_SAMPLES_PER_CHANNEL],
            last_voice_above_gate: None,
            speaking: HashMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Turning it on fails if the microphone can't be opened: check `is_enabled` afterwards.
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        if enabled {
            self.reopen_capture();
            self.enabled = self.capture.is_some();
        } else {
            self.enabled = false;
            self.close_capture();
            self.last_voice_above_gate = None;
        }
    }

    pub fn set_mic_id(&mut self, mic_id: u32) {
        if self.mic_id != mic_id {
            self.mic_id = mic_id;
            if self.enabled {
                self.reopen_capture();
                self.enabled = self.capture.is_some();
            }
        }
    }

    pub fn set_gain_pct(&mut self, pct: u16) {
        self.gain_pct = pct.clamp(20, 150);
    }

    pub fn set_gate_level(&mut self, level: u8) {
        self.gate_level = level.min(2);
    }

    pub fn gate_label(level: u8) -> &'static str {
        match level {
            0 => "Low",
            2 => "High",
            _ => "Medium",
        }
    }

    fn gate_rms_threshold(&self) -> f32 {
        match self.gate_level {
            0 => 280.0,
            2 => 1400.0,
            _ => 650.0,
        }
    }

    fn close_capture(&mut self) {
        if let Some(stream) = self.capture.take() {
            unsafe {
                SDL_DestroyAudioStream(stream);
            }
        }
    }

    fn reopen_capture(&mut self) {
        self.close_capture();
        let spec = SDL_AudioSpec {
            format: SDL_AudioFormat::S16,
            channels: 1,
            freq: 48_000,
        };
        let dev = if self.mic_id == 0 {
            SDL_AUDIO_DEVICE_DEFAULT_RECORDING
        } else {
            SDL_AudioDeviceID(self.mic_id)
        };
        let stream = unsafe {
            if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                warn!("SDL_InitSubSystem(SDL_INIT_AUDIO) failed for mic capture");
                return;
            }
            let s = SDL_OpenAudioDeviceStream(dev, &spec, None, std::ptr::null_mut());
            if s.is_null() {
                warn!(
                    mic_id = self.mic_id,
                    "Failed to open SDL3 mic capture stream"
                );
                return;
            }
            if !SDL_ResumeAudioStreamDevice(s) {
                SDL_DestroyAudioStream(s);
                warn!("Failed to resume SDL3 mic capture device");
                return;
            }
            s
        };
        if self.encoder.is_none() {
            match VoiceEncoder::new() {
                Ok(enc) => self.encoder = Some(enc),
                Err(err) => {
                    warn!("Failed to init Opus voice encoder: {err}");
                    unsafe {
                        SDL_DestroyAudioStream(stream);
                    }
                    return;
                }
            }
        }
        info!(mic_id = self.mic_id, "Netplay voice capture stream started");
        self.capture = Some(stream);
    }

    fn ensure_playback(&mut self, slot: u8) -> Option<*mut SDL_AudioStream> {
        if let Some(&s) = self.playback.get(&slot) {
            return Some(s);
        }
        let spec = SDL_AudioSpec {
            format: SDL_AudioFormat::S16,
            channels: 1,
            freq: 48_000,
        };
        let stream = unsafe {
            if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                return None;
            }
            let s = SDL_OpenAudioDeviceStream(
                SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
                &spec,
                None,
                std::ptr::null_mut(),
            );
            if s.is_null() {
                return None;
            }
            if !SDL_ResumeAudioStreamDevice(s) {
                SDL_DestroyAudioStream(s);
                return None;
            }
            s
        };
        self.playback.insert(slot, stream);
        Some(stream)
    }

    /// Drains ready 20 ms microphone frames, applies gain & noise gate, and returns Opus packets.
    pub fn poll_capture(&mut self, local_slot: u8, local_name: &str) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        if !self.enabled {
            return packets;
        }
        let Some(stream) = self.capture else {
            return packets;
        };
        let frame_bytes = (OPUS_FRAME_SAMPLES_PER_CHANNEL * std::mem::size_of::<i16>()) as i32;
        let threshold = self.gate_rms_threshold();
        let gain = f32::from(self.gain_pct) / 100.0;

        loop {
            let avail = unsafe { SDL_GetAudioStreamAvailable(stream) };
            if avail < frame_bytes {
                break;
            }
            let read = unsafe {
                SDL_GetAudioStreamData(stream, self.pcm_buf.as_mut_ptr().cast(), frame_bytes)
            };
            if read < frame_bytes {
                break;
            }

            let mut sum_sq: f64 = 0.0;
            for sample in &mut self.pcm_buf {
                let scaled = (f32::from(*sample) * gain).clamp(-32768.0, 32767.0) as i16;
                *sample = scaled;
                let s = f64::from(scaled);
                sum_sq += s * s;
            }
            let rms = (sum_sq / self.pcm_buf.len() as f64).sqrt() as f32;
            let now = Instant::now();
            let active = if rms >= threshold {
                self.last_voice_above_gate = Some(now);
                true
            } else {
                self.last_voice_above_gate
                    .is_some_and(|ts| now.saturating_duration_since(ts) < VOICE_HANGOVER)
            };

            if active {
                self.speaking.insert(
                    local_slot,
                    (format!("P{} {}", local_slot + 1, local_name), now),
                );
                if let Some(enc) = self.encoder.as_mut() {
                    if let Ok(opus) = enc.encode_mono_20ms(&self.pcm_buf) {
                        if !opus.is_empty() {
                            packets.push(opus);
                        }
                    }
                }
            }
        }
        packets
    }

    /// Decodes an incoming remote Opus voice packet, plays it, and updates the speaking overlay.
    pub fn play_remote(&mut self, slot: u8, player_name: &str, opus: &[u8]) {
        if opus.is_empty() || slot >= MAX_SPEAKERS {
            return;
        }
        let decoder = match self.decoders.entry(slot) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => match VoiceDecoder::new() {
                Ok(dec) => v.insert(dec),
                Err(_) => return,
            },
        };
        let Ok(pcm) = decoder.decode_mono(opus) else {
            return;
        };
        if pcm.is_empty() {
            return;
        }
        self.speaking.insert(
            slot,
            (format!("P{} {}", slot + 1, player_name), Instant::now()),
        );
        if let Some(stream) = self.ensure_playback(slot) {
            // SAFETY: opened by `ensure_playback` as mono `i16`, and destroyed only in `shutdown`.
            unsafe { play_without_delay(stream, &pcm, 1, MAX_VOICE_DELAY_MS) };
        }
    }

    /// Returns the sorted list of currently speaking players (e.g. `["P1 rhellxt", "P2 guest"]`).
    pub fn active_speakers(&mut self) -> Vec<String> {
        self.speaking
            .retain(|_, (_, ts)| ts.elapsed() < SPEAKING_OVERLAY_TTL);
        let mut entries: Vec<(u8, String)> = self
            .speaking
            .iter()
            .map(|(&slot, (label, _))| (slot, label.clone()))
            .collect();
        entries.sort_by_key(|(slot, _)| *slot);
        entries.into_iter().map(|(_, label)| label).collect()
    }

    pub fn shutdown(&mut self) {
        self.enabled = false;
        self.close_capture();
        for (_, stream) in self.playback.drain() {
            unsafe {
                SDL_DestroyAudioStream(stream);
            }
        }
        self.decoders.clear();
        self.speaking.clear();
    }
}

impl Drop for VoiceEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdl3_sys::audio::SDL_CreateAudioStream;

    #[test]
    fn audio_nobody_plays_does_not_pile_up() {
        let spec = SDL_AudioSpec {
            format: SDL_AudioFormat::S16,
            channels: 2,
            freq: 48_000,
        };
        // SAFETY: a stream of its own, without a device, destroyed at the end.
        unsafe {
            let stream = SDL_CreateAudioStream(&spec, &spec);
            assert!(!stream.is_null());
            let chunk = vec![0i16; 48 * 20 * 2];
            for _ in 0..100 {
                play_without_delay(stream, &chunk, 2, 160);
            }
            let waiting_ms = SDL_GetAudioStreamQueued(stream) / (48 * 2 * 2);
            SDL_DestroyAudioStream(stream);
            assert!((20..=180).contains(&waiting_ms), "{waiting_ms}");
        }
    }
}
