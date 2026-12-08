use crate::codec::{self, Packet, PCM_RATE};
use tokio::time::{Duration, Instant};

const MIN_VIDEO_BYTES_PER_SECOND: u32 = 1024;
const PROBE_PACKETS: u8 = 8;
const INITIAL_RATE_WITHOUT_PROBE: u16 = 6000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub rate: u16,
    pub live_video: u32,
    pub paused_video: u32,
}

impl Settings {
    pub fn command(self) -> String {
        format!(
            "FMT:{}:{}:{}",
            self.rate, self.live_video, self.paused_video
        )
    }
}

pub struct Link {
    maximum: usize,
    bytes_per_second: f64,
    last_window: Option<DeliveryWindow>,
}

#[derive(Clone, Copy)]
struct DeliveryWindow {
    rate: u16,
    samples: u64,
    duration: Duration,
    dropped: u64,
}

impl DeliveryWindow {
    fn has_shortfall(self) -> bool {
        (self.samples as f64) < 0.99 * f64::from(self.rate) * self.duration.as_secs_f64()
    }
}

impl Link {
    pub fn new(maximum: usize, bytes_per_second: f64) -> Self {
        Self {
            maximum,
            bytes_per_second,
            last_window: None,
        }
    }

    pub fn preferred(&self) -> Settings {
        let rate = if self.bytes_per_second > 0.0 {
            codec::rate_for_budget(0.82 * self.bytes_per_second, self.maximum)
        } else {
            INITIAL_RATE_WITHOUT_PROBE
        };
        self.settings(rate)
    }

    fn settings(&self, rate: u16) -> Settings {
        let live = (self.bytes_per_second * 0.90 - codec::bytes_per_second(rate, self.maximum))
            .clamp(0.0, 4000.0) as u32;
        let paused = (self.bytes_per_second * 0.84).min(8000.0) as u32;
        let budget = |bytes| {
            if self.maximum >= 40 && bytes >= MIN_VIDEO_BYTES_PER_SECOND {
                bytes
            } else {
                0
            }
        };
        Settings {
            rate,
            live_video: budget(live.min(paused)),
            paused_video: budget(paused),
        }
    }

    pub fn record_delivery(
        &mut self,
        rate: u16,
        samples: u64,
        duration: Duration,
        dropped: u64,
    ) -> Option<Settings> {
        let window = DeliveryWindow {
            rate,
            samples,
            duration,
            dropped,
        };
        let previous = self.last_window.replace(window)?;
        if previous.rate != rate || !previous.has_shortfall() || !window.has_shortfall() {
            return None;
        }
        let total_samples = previous.samples + samples;
        let seconds = (previous.duration + duration).as_secs_f64();
        let expected = f64::from(rate) * seconds;
        // A packet crossing the window boundary can look like missing audio.
        // When sequence numbers are contiguous, allow for that full packet.
        let packet_slack = if previous.dropped + dropped == 0 {
            codec::frames_per_packet(rate, self.maximum) as f64
        } else {
            0.0
        };
        if total_samples == 0 || expected - total_samples as f64 <= expected * 0.01 + packet_slack {
            return None;
        }
        let average = total_samples as f64 / seconds;
        let next_rate = (average.round() as u16).clamp(codec::MIN_RATE, rate);
        self.bytes_per_second =
            codec::bytes_per_second(rate, self.maximum) * average / f64::from(rate);
        let mut next = self.settings(next_rate);
        next.live_video = 0;
        Some(next)
    }

    pub fn record_probe(&mut self, bytes_per_second: f64, current_rate: u16) -> Settings {
        self.bytes_per_second = if self.bytes_per_second == 0.0 {
            bytes_per_second
        } else {
            0.4 * self.bytes_per_second + 0.6 * bytes_per_second
        };
        let candidate = self.preferred().rate;
        // Only sustained spare bandwidth raises the rate. Live measurements
        // handle reductions, since the probe competes for what audio leaves free.
        let rate = if candidate.saturating_sub(current_rate) > current_rate / 100 {
            candidate
        } else {
            current_rate
        };
        self.settings(rate)
    }

    pub fn reset_delivery(&mut self) {
        self.last_window = None;
    }
}

pub struct BandwidthProbe {
    deadline: Instant,
    first: Option<(Instant, u64)>,
    packets: u8,
}

impl BandwidthProbe {
    pub fn new(now: Instant) -> Self {
        Self {
            deadline: now + Duration::from_secs(3),
            first: None,
            packets: 0,
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub fn receive(&mut self, now: Instant, total_bytes: u64) -> Option<f64> {
        if self.expired(now) {
            return None;
        }
        self.packets += 1;
        let (first, bytes) = *self.first.get_or_insert((now, total_bytes));
        (self.packets == PROBE_PACKETS).then(|| {
            (total_bytes - bytes) as f64 / now.duration_since(first).as_secs_f64().max(0.02)
        })
    }
}

#[derive(Default)]
pub struct Playback {
    expected_sequence: Option<u16>,
    previous: Option<f32>,
    owed_frames: f64,
}

impl Playback {
    pub fn decode(&mut self, packet: &Packet, mut output: impl FnMut(f32)) -> Option<u16> {
        let dropped = self
            .expected_sequence
            .map_or(0, |next| packet.sequence.wrapping_sub(next));
        if dropped >= 0x8000 {
            return None;
        }
        self.expected_sequence = Some(packet.sequence.wrapping_add(1));
        let frames_per_sample = f64::from(PCM_RATE) / f64::from(packet.rate);
        packet.decode(|sample| {
            let target = f32::from(sample) / 32768.0;
            let previous = self.previous.replace(target).unwrap_or(target);
            let total = self.owed_frames + frames_per_sample;
            let frames = total as u32;
            for index in 1..=frames {
                let position = (f64::from(index) - self.owed_frames) / frames_per_sample;
                output(previous + (target - previous) * position as f32);
            }
            self.owed_frames = total - f64::from(frames);
        });
        Some(dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_follows_the_average_of_sustained_delivery() {
        let mut link = Link::new(244, 20_000.0);
        let current = link.preferred().rate;
        assert!(current > 16_000);
        let second = Duration::from_secs(1);
        assert!(link.record_delivery(current, 5900, second, 12).is_none());
        let lower = link.record_delivery(current, 6100, second, 12).unwrap();
        assert_eq!(lower.rate, 6000);
        assert_eq!(lower.live_video, 0);
        link.reset_delivery();
        assert!(link.record_delivery(6000, 3800, second, 3).is_none());
        let weaker = link.record_delivery(6000, 3846, second, 3).unwrap();
        assert_eq!(weaker.rate, 3823);
        let recovered = link.record_probe(16_000.0, weaker.rate);
        assert!(recovered.rate > 6000 && recovered.rate < 24_000);
    }

    #[test]
    fn brief_delivery_jitter_keeps_the_current_settings() {
        let mut link = Link::new(512, 3200.0);
        let duration = Duration::from_millis(1040);
        // A perfectly healthy 6 kHz stream delivers six 168 ms packets in
        // most windows. Two windows can contain fewer samples than expected.
        assert!(link.record_delivery(6000, 6048, duration, 0).is_none());
        assert!(link.record_delivery(6000, 6048, duration, 0).is_none());
        assert!(link.record_delivery(6000, 7056, duration, 0).is_none());
    }

    #[test]
    fn playback_keeps_its_clock_and_sequence_across_sampling_rates() {
        let mut playback = Playback::default();
        let mut frames = 0;
        let mut expected = 0.0;
        for (sequence, rate) in [16_000_u16, 6000, 7427, 11_271].into_iter().enumerate() {
            let mut bytes = vec![0; codec::packet_bytes(rate, 512)];
            bytes[0] = b'A';
            bytes[1..3].copy_from_slice(&rate.to_le_bytes());
            bytes[3] = sequence as u8;
            let packet = Packet::parse(&bytes, 512).unwrap();
            assert_eq!(playback.decode(&packet, |_| frames += 1), Some(0));
            expected += packet.frames() as f64 * f64::from(PCM_RATE) / f64::from(rate);
            assert_eq!(frames, expected as usize);
            assert_eq!(
                playback.decode(&packet, |_| panic!("duplicate packet played")),
                None
            );
        }
    }
}
