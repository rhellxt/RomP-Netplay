//! Turns the Guest's incoming video packets into complete pictures, in order.
//!
//! Over the internet packets get lost, and those sent again arrive late. Used as they come, they
//! mix pieces of different pictures, and every picture after a missing one is drawn on top of the
//! wrong image. Here packets are put back in order and, after a real loss, nothing is shown until
//! the next keyframe.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::packet::Packet;
use webrtc::rtp::packetizer::Depacketizer;

/// How long a missing packet may take. Lost ones are requested again every 100 ms.
const MAX_WAIT: Duration = Duration::from_millis(130);
const MAX_HELD: usize = 512;
/// A packet this far from the expected one means the numbering restarted.
const MAX_JUMP: i64 = 3000;
/// Some encoders may never mark a keyframe as IDR; better an imperfect picture than none.
const MAX_KEYFRAME_WAIT: Duration = Duration::from_secs(4);

/// Puts packets back in sequence order.
struct Reorder {
    next: Option<i64>,
    held: BTreeMap<i64, Packet>,
    gap_since: Option<Instant>,
}

impl Reorder {
    fn new() -> Self {
        Self {
            next: None,
            held: BTreeMap::new(),
            gap_since: None,
        }
    }

    /// Returns the packets that are ready; `true` marks one that comes after a loss.
    fn push(&mut self, packet: Packet, now: Instant) -> Vec<(bool, Packet)> {
        let seq = packet.header.sequence_number;
        let mut lost = false;
        let mut next = *self.next.get_or_insert(i64::from(seq));
        let distance = i64::from(seq.wrapping_sub(next as u16) as i16);
        if distance.abs() > MAX_JUMP {
            self.held.clear();
            self.gap_since = None;
            next = i64::from(seq);
            lost = true;
            self.held.insert(next, packet);
        } else if distance >= 0 {
            self.held.insert(next + distance, packet);
        } else {
            return Vec::new(); // Its turn has passed, or it is a duplicate.
        }

        let mut ready = Vec::new();
        loop {
            while let Some(packet) = self.held.remove(&next) {
                ready.push((std::mem::take(&mut lost), packet));
                next += 1;
                self.gap_since = None;
            }
            let Some(&first) = self.held.keys().next() else {
                break;
            };
            let since = *self.gap_since.get_or_insert(now);
            if now.saturating_duration_since(since) < MAX_WAIT && self.held.len() <= MAX_HELD {
                break;
            }
            next = first;
            lost = true;
        }
        self.next = Some(next);
        ready
    }
}

/// Assembles complete, decodable H.264 access units from RTP packets.
pub(crate) struct VideoReceiver {
    order: Reorder,
    depacketizer: H264Packet,
    unit: Vec<u8>,
    timestamp: Option<u32>,
    /// The unit being assembled misses a piece.
    broken: bool,
    /// Since when a keyframe is needed.
    needs_keyframe: Option<Instant>,
}

impl VideoReceiver {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            order: Reorder::new(),
            depacketizer: H264Packet::default(),
            unit: Vec::new(),
            timestamp: None,
            broken: false,
            needs_keyframe: Some(now),
        }
    }

    /// Whether the Host should be asked for a keyframe.
    pub(crate) fn needs_keyframe(&self) -> bool {
        self.needs_keyframe.is_some()
    }

    /// Call when a unit returned by `push` couldn't be used: the ones after it depend on it.
    pub(crate) fn unit_dropped(&mut self, now: Instant) {
        self.needs_keyframe.get_or_insert(now);
    }

    /// Adds one packet and returns the units it completes.
    pub(crate) fn push(&mut self, packet: Packet, now: Instant) -> Vec<Vec<u8>> {
        let mut units = Vec::new();
        for (lost, packet) in self.order.push(packet, now) {
            if self.timestamp != Some(packet.header.timestamp) {
                if !lost {
                    // No end marker, but the next picture started.
                    units.extend(self.finish(now));
                }
                self.unit.clear();
                self.broken = false;
                self.timestamp = Some(packet.header.timestamp);
            }
            if lost {
                self.broken = true;
                self.needs_keyframe.get_or_insert(now);
                self.depacketizer = H264Packet::default();
            }
            if let Ok(nal) = self.depacketizer.depacketize(&packet.payload) {
                self.unit.extend_from_slice(&nal);
            }
            if packet.header.marker {
                units.extend(self.finish(now));
            }
        }
        units
    }

    fn finish(&mut self, now: Instant) -> Option<Vec<u8>> {
        let unit = std::mem::take(&mut self.unit);
        if unit.is_empty() || std::mem::take(&mut self.broken) {
            return None;
        }
        if let Some(since) = self.needs_keyframe {
            if !has_idr(&unit) && now.saturating_duration_since(since) < MAX_KEYFRAME_WAIT {
                return None;
            }
            self.needs_keyframe = None;
        }
        Some(unit)
    }
}

/// Whether an Annex-B unit has an IDR slice (NAL type 5).
fn has_idr(unit: &[u8]) -> bool {
    unit.windows(4)
        .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    const KEY: u8 = 0x65;
    const DELTA: u8 = 0x41;

    /// One picture in one packet. The payload carries `id` to tell pictures apart.
    fn picture(seq: u16, kind: u8, id: u8) -> Packet {
        let mut packet = Packet::default();
        packet.header.sequence_number = seq;
        packet.header.timestamp = u32::from(id) * 1500;
        packet.header.marker = true;
        packet.payload = Bytes::from(vec![kind, id, 0xAA]);
        packet
    }

    fn ids(units: Vec<Vec<u8>>) -> Vec<u8> {
        units.iter().map(|u| u[u.len() - 2]).collect()
    }

    #[test]
    fn late_packets_are_put_back_in_order_across_the_wrap() {
        let now = Instant::now();
        let mut rx = VideoReceiver::new(now);
        let mut seen = ids(rx.push(picture(65534, KEY, 1), now));
        seen.extend(ids(rx.push(picture(0, DELTA, 3), now)));
        seen.extend(ids(rx.push(picture(1, DELTA, 4), now)));
        assert_eq!(seen, [1]);
        seen.extend(ids(rx.push(picture(65535, DELTA, 2), now)));
        assert_eq!(seen, [1, 2, 3, 4]);
        assert!(!rx.needs_keyframe());
        // Sent twice: ignored.
        assert!(rx.push(picture(65535, DELTA, 2), now).is_empty());
    }

    #[test]
    fn after_a_loss_nothing_is_shown_until_a_keyframe() {
        let now = Instant::now();
        let later = now + MAX_WAIT;
        let mut rx = VideoReceiver::new(now);
        assert_eq!(ids(rx.push(picture(10, KEY, 1), now)), [1]);
        assert!(rx.push(picture(12, DELTA, 3), now).is_empty());
        assert!(rx.push(picture(13, DELTA, 4), later).is_empty());
        assert!(rx.needs_keyframe());
        assert!(rx.push(picture(14, DELTA, 5), later).is_empty());
        assert_eq!(ids(rx.push(picture(15, KEY, 6), later)), [6]);
        assert_eq!(ids(rx.push(picture(16, DELTA, 7), later)), [7]);
        assert!(!rx.needs_keyframe());
    }

    #[test]
    fn a_picture_missing_a_piece_is_never_returned() {
        let now = Instant::now();
        let later = now + MAX_WAIT;
        let mut rx = VideoReceiver::new(now);
        rx.push(picture(1, KEY, 1), now);
        let mut first = picture(2, KEY, 2);
        first.header.marker = false;
        assert!(rx.push(first, now).is_empty());
        // 3 is lost; 4 ends the same picture.
        assert!(rx.push(picture(4, KEY, 2), now).is_empty());
        assert!(rx.push(picture(5, DELTA, 3), later).is_empty());
        assert!(rx.needs_keyframe());
    }

    #[test]
    fn a_new_numbering_is_accepted() {
        let now = Instant::now();
        let mut rx = VideoReceiver::new(now);
        rx.push(picture(1, KEY, 1), now);
        // It may start in the middle of a picture, so the first one isn't trusted.
        assert!(rx.push(picture(20_000, DELTA, 2), now).is_empty());
        assert_eq!(ids(rx.push(picture(20_001, KEY, 3), now)), [3]);
    }

    #[test]
    fn an_encoder_without_idr_is_shown_in_the_end() {
        let now = Instant::now();
        let mut rx = VideoReceiver::new(now);
        assert!(rx.push(picture(1, DELTA, 1), now).is_empty());
        let later = now + MAX_KEYFRAME_WAIT;
        assert_eq!(ids(rx.push(picture(2, DELTA, 2), later)), [2]);
    }
}
