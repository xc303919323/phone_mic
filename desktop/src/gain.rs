use std::sync::atomic::{AtomicU32, Ordering};

pub const DEFAULT_DB: f32 = 6.0;
pub const MAX_DB: f32 = 18.0;

pub struct Gain(AtomicU32);

impl Default for Gain {
    fn default() -> Self {
        Self(AtomicU32::new(DEFAULT_DB.to_bits()))
    }
}

impl Gain {
    pub fn set_decibels(&self, decibels: f32) {
        self.0
            .store(decibels.clamp(0.0, MAX_DB).to_bits(), Ordering::Relaxed);
    }

    pub fn multiplier(&self) -> f32 {
        let decibels = f32::from_bits(self.0.load(Ordering::Relaxed));
        10.0_f32.powf(decibels / 20.0)
    }
}

pub fn amplify(sample: f32, multiplier: f32) -> f32 {
    let amplified = sample * multiplier;
    // Preserve quiet signals and ease peaks into the available headroom.
    const KNEE: f32 = 0.85;
    let excess = (amplified.abs() - KNEE).max(0.0);
    let headroom = 1.0 - KNEE;
    let limited = amplified.abs().min(KNEE) + headroom * excess / (headroom + excess);
    limited.copysign(amplified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_quiet_speech_and_limits_peaks() {
        let gain = Gain::default();
        assert!((amplify(0.1, gain.multiplier()) - 0.1995).abs() < 0.001);
        gain.set_decibels(MAX_DB);
        assert!((0.95..1.0).contains(&amplify(1.0, gain.multiplier())));
        assert!((-1.0..-0.95).contains(&amplify(-1.0, gain.multiplier())));
    }
}
