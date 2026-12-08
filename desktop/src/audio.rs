use crate::codec::{self, Packet, PCM_RATE};
use std::time::Duration;

const INITIAL_INCREASE_DELAY: Duration = Duration::from_secs(2);
const RECOVERY_INCREASE_DELAY: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub rate: u16,
}

impl Settings {
    pub const INITIAL: Self = Self { rate: 6000 };

    pub fn command(self) -> String {
        format!("FMT:{}:0:0", self.rate)
    }
}

pub struct Link {
    maximum: usize,
    last_window: Option<DeliveryWindow>,
    stable_for: Duration,
    recovering_bandwidth: bool,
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
    pub fn new(maximum: usize) -> Self {
        Self {
            maximum,
            last_window: None,
            stable_for: Duration::ZERO,
            recovering_bandwidth: false,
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
        let previous = self
            .last_window
            .replace(window)
            .filter(|old| old.rate == rate);
        if samples == 0 {
            self.recovering_bandwidth = true;
            self.stable_for = Duration::ZERO;
            return None;
        }
        if previous.is_none() {
            self.stable_for = Duration::ZERO;
        }
        let packet_frames = codec::frames_per_packet(rate, self.maximum) as f64;
        if let Some(old) = previous.filter(|old| old.has_shortfall() && window.has_shortfall()) {
            let seconds = (old.duration + duration).as_secs_f64();
            let expected = f64::from(rate) * seconds;
            let received = (old.samples + samples) as f64;
            // A packet crossing the measurement boundary can explain one packet's deficit.
            let slack = if old.dropped + dropped == 0 {
                packet_frames
            } else {
                0.0
            };
            if received < expected * 0.99 - slack {
                self.recovering_bandwidth = true;
                self.reset_delivery();
                let next = ((received / seconds).round() as u16).max(codec::MIN_RATE);
                return (next < rate).then_some(Settings { rate: next });
            }
        }
        if dropped > 0
            || (samples as f64 + packet_frames) < f64::from(rate) * duration.as_secs_f64() * 0.99
        {
            self.stable_for = Duration::ZERO;
            return None;
        }
        self.stable_for += duration;
        let (wait, step) = if self.recovering_bandwidth {
            (RECOVERY_INCREASE_DELAY, rate / 8)
        } else {
            (INITIAL_INCREASE_DELAY, rate / 2)
        };
        if self.stable_for < wait || rate >= codec::MAX_RATE {
            return None;
        }
        let old = previous.filter(|old| old.dropped == 0)?;
        let expected = f64::from(rate) * (old.duration + duration).as_secs_f64();
        if ((old.samples + samples) as f64) < expected * 0.99 {
            return None;
        }
        self.reset_delivery();
        Some(Settings {
            rate: rate.saturating_add(step.max(1)).min(codec::MAX_RATE),
        })
    }

    pub fn reset_delivery(&mut self) {
        self.last_window = None;
        self.stable_for = Duration::ZERO;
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
        let mut link = Link::new(244);
        let current = 16_000;
        let second = Duration::from_secs(1);
        assert!(link.record_delivery(current, 5900, second, 12).is_none());
        let lower = link.record_delivery(current, 6100, second, 12).unwrap();
        assert_eq!(lower.rate, 6000);
        assert_eq!(lower.command(), "FMT:6000:0:0");
        link.reset_delivery();
        assert!(link.record_delivery(6000, 3800, second, 3).is_none());
        let weaker = link.record_delivery(6000, 3846, second, 3).unwrap();
        assert_eq!(weaker.rate, 3823);
        for _ in 0..7 {
            assert!(link.record_delivery(weaker.rate, 3823, second, 0).is_none());
        }
        let recovered = link.record_delivery(weaker.rate, 3823, second, 0).unwrap();
        assert_eq!(recovered.rate, 4300);
    }

    #[test]
    fn brief_delivery_jitter_keeps_the_current_settings() {
        let mut link = Link::new(512);
        let duration = Duration::from_millis(1040);
        // A perfectly healthy 6 kHz stream delivers six 168 ms packets in
        // most windows. Two windows can contain fewer samples than expected.
        assert!(link.record_delivery(6000, 6048, duration, 0).is_none());
        assert!(link.record_delivery(6000, 6048, duration, 0).is_none());
        assert_eq!(
            link.record_delivery(6000, 7056, duration, 0).unwrap().rate,
            9000
        );
    }

    #[test]
    fn an_empty_receive_window_does_not_set_a_rate_or_trigger_an_increase() {
        let mut link = Link::new(244);
        let second = Duration::from_secs(1);
        assert!(link.record_delivery(6000, 2000, second, 3).is_none());
        assert!(link.record_delivery(6000, 0, second, 0).is_none());
        assert!(link.record_delivery(6000, 6000, second, 0).is_none());
        assert!(link.record_delivery(6000, 6000, second, 0).is_none());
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
