//! Mixes everyone's voice into the single audio track each browser Guest receives.
//!
//! Forwarding every speaker's packets into one track plays them one after the other: two people
//! talking at once come out chopped and ever later. RomP Guests get the packets separately, through
//! the `voice` DataChannel, and don't need this.

use crate::media::{VoiceDecoder, VoiceEncoder, OPUS_FRAME_SAMPLES_PER_CHANNEL as FRAME};
use std::collections::{HashMap, VecDeque};
use tracing::warn;

/// Audio held before a speaker starts to be heard, so that uneven arrival doesn't leave holes.
const START_SAMPLES: usize = FRAME * 2;
/// Turns a speaker may wait for `START_SAMPLES`, for sounds shorter than that.
const START_TICKS: u8 = 2;
/// The most a speaker may be behind; older audio is dropped.
const MAX_SAMPLES: usize = FRAME * 6;

struct Speaker {
    decoder: VoiceDecoder,
    pcm: VecDeque<i16>,
    playing: bool,
    waited: u8,
}

impl Speaker {
    fn next_frame(&mut self) -> Option<Vec<i16>> {
        if self.pcm.is_empty() {
            self.playing = false;
            self.waited = 0;
            return None;
        }
        if !self.playing {
            if self.pcm.len() < START_SAMPLES && self.waited < START_TICKS {
                self.waited += 1;
                return None;
            }
            self.playing = true;
        }
        let ready = self.pcm.len().min(FRAME);
        let mut frame: Vec<i16> = self.pcm.drain(..ready).collect();
        frame.resize(FRAME, 0);
        Some(frame)
    }
}

/// Call [`VoiceMixer::tick`] every 20 ms while [`VoiceMixer::is_active`].
#[derive(Default)]
pub(crate) struct VoiceMixer {
    speakers: HashMap<String, Speaker>,
    encoders: HashMap<String, VoiceEncoder>,
}

impl VoiceMixer {
    /// Adds one Opus packet spoken by `speaker`.
    pub(crate) fn push(&mut self, speaker: &str, opus: &[u8]) {
        if !self.speakers.contains_key(speaker) {
            match VoiceDecoder::new() {
                Ok(decoder) => {
                    self.speakers.insert(
                        speaker.to_owned(),
                        Speaker {
                            decoder,
                            pcm: VecDeque::new(),
                            playing: false,
                            waited: 0,
                        },
                    );
                }
                Err(err) => {
                    warn!(error = %err, "Could not mix a player's voice");
                    return;
                }
            }
        }
        let Some(entry) = self.speakers.get_mut(speaker) else {
            return;
        };
        let Ok(pcm) = entry.decoder.decode_mono(opus) else {
            return;
        };
        if entry.pcm.is_empty() {
            entry.playing = false;
            entry.waited = 0;
        }
        entry.pcm.extend(pcm);
        let excess = entry.pcm.len().saturating_sub(MAX_SAMPLES);
        entry.pcm.drain(..excess);
    }

    pub(crate) fn is_active(&self) -> bool {
        self.speakers.values().any(|s| !s.pcm.is_empty())
    }

    /// Forgets a player who left, as speaker and as listener.
    pub(crate) fn remove(&mut self, player: &str) {
        self.speakers.remove(player);
        self.encoders.remove(player);
    }

    /// Returns the next 20 ms for each listener: everyone else's voice, without their own.
    pub(crate) fn tick<'a>(
        &mut self,
        listeners: impl Iterator<Item = &'a str>,
    ) -> Vec<(&'a str, Vec<u8>)> {
        let frames: Vec<(String, Vec<i16>)> = self
            .speakers
            .iter_mut()
            .filter_map(|(id, s)| Some((id.clone(), s.next_frame()?)))
            .collect();
        let mut out = Vec::new();
        for listener in listeners {
            let mut others = frames
                .iter()
                .filter(|(id, _)| id != listener)
                .map(|(_, pcm)| pcm)
                .peekable();
            if others.peek().is_none() {
                continue;
            }
            let mut mix = vec![0i16; FRAME];
            for pcm in others {
                for (sum, sample) in mix.iter_mut().zip(pcm) {
                    *sum = sum.saturating_add(*sample);
                }
            }
            if !self.encoders.contains_key(listener) {
                match VoiceEncoder::new() {
                    Ok(encoder) => {
                        self.encoders.insert(listener.to_owned(), encoder);
                    }
                    Err(err) => {
                        warn!(error = %err, "Could not mix voices for a Guest");
                        continue;
                    }
                }
            }
            if let Some(Ok(opus)) = self
                .encoders
                .get_mut(listener)
                .map(|e| e.encode_mono_20ms(&mix))
            {
                if !opus.is_empty() {
                    out.push((listener, opus));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(packets: usize) -> Vec<Vec<u8>> {
        let mut encoder = VoiceEncoder::new().unwrap();
        (0..packets)
            .map(|p| {
                let pcm: Vec<i16> = (0..FRAME)
                    .map(|i| (((p * FRAME + i) as f32 * 0.05).sin() * 8000.0) as i16)
                    .collect();
                encoder.encode_mono_20ms(&pcm).unwrap()
            })
            .collect()
    }

    #[test]
    fn two_speakers_take_as_long_as_one() {
        let mut mixer = VoiceMixer::default();
        let mut heard: HashMap<&str, usize> = HashMap::new();
        for packet in speech(50) {
            mixer.push("a", &packet);
            mixer.push("b", &packet);
            for (who, _) in mixer.tick(["a", "b", "c"].into_iter()) {
                *heard.entry(who).or_default() += 1;
            }
        }
        while mixer.is_active() {
            for (who, _) in mixer.tick(["a", "b", "c"].into_iter()) {
                *heard.entry(who).or_default() += 1;
            }
        }
        // 50 packets each, heard at the same time: 50 for everyone, not 100 for "c".
        assert_eq!((heard["a"], heard["b"], heard["c"]), (50, 50, 50));
    }

    #[test]
    fn nobody_hears_themselves() {
        let mut mixer = VoiceMixer::default();
        for packet in speech(4) {
            mixer.push("a", &packet);
        }
        assert!(mixer.tick(["a"].into_iter()).is_empty());
        assert_eq!(mixer.tick(["b"].into_iter()).len(), 1);
    }

    #[test]
    fn a_burst_does_not_add_lasting_delay() {
        let mut mixer = VoiceMixer::default();
        for packet in speech(100) {
            mixer.push("a", &packet);
        }
        let mut ticks = 0;
        while mixer.is_active() {
            mixer.tick(["b"].into_iter());
            ticks += 1;
        }
        assert!(ticks <= MAX_SAMPLES / FRAME, "{ticks}");
    }

    #[test]
    fn a_single_short_sound_is_still_heard() {
        let mut mixer = VoiceMixer::default();
        mixer.push("a", &speech(1)[0]);
        let mut heard = 0;
        while mixer.is_active() {
            heard += mixer.tick(["b"].into_iter()).len();
        }
        assert_eq!(heard, 1);
    }
}
