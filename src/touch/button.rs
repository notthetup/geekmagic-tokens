/// A touch drops the reading below `PRESS` percent of the untouched baseline;
/// it counts as released once back above `RELEASE` percent.
const PRESS: u32 = 80;
const RELEASE: u32 = 90;
/// Samples in a row needed to change state (samples are ~15 ms apart).
const CONFIRM: u8 = 2;
/// Quiet time after a release before another press counts.
const DEBOUNCE_MS: u64 = 200;
/// A "press" longer than this is drift, not a finger: re-learn the baseline.
const STUCK_MS: u64 = 5000;

pub struct Detector {
    /// Untouched level, scaled by 16 so the slow average keeps its fraction.
    baseline16: u32,
    pressed_at: Option<u64>,
    released_at: u64,
    consecutive: u8,
}

impl Detector {
    pub fn new(baseline: u16, now: u64) -> Self {
        Self {
            baseline16: u32::from(baseline) * 16,
            pressed_at: None,
            released_at: now,
            consecutive: 0,
        }
    }

    pub fn baseline(&self) -> u32 {
        self.baseline16 / 16
    }

    /// Feeds one sample; true on the sample that confirms a new press.
    pub fn update(&mut self, sample: u16, now: u64) -> bool {
        let sample = u32::from(sample);
        let baseline = self.baseline();
        if let Some(pressed_at) = self.pressed_at {
            if now - pressed_at > STUCK_MS {
                self.baseline16 = sample * 16;
                self.release(now);
            } else if self.confirmed(sample * 100 >= baseline * RELEASE) {
                self.release(now);
            }
            return false;
        }
        if sample * 100 > baseline * RELEASE {
            // Clearly untouched: follow slow drift (about a second to settle).
            self.baseline16 = self.baseline16 - self.baseline16 / 64 + sample / 4;
        }
        if self.confirmed(sample * 100 <= baseline * PRESS) && now - self.released_at > DEBOUNCE_MS
        {
            self.pressed_at = Some(now);
            return true;
        }
        false
    }

    fn confirmed(&mut self, condition: bool) -> bool {
        self.consecutive = if condition { self.consecutive + 1 } else { 0 };
        if self.consecutive >= CONFIRM {
            self.consecutive = 0;
            return true;
        }
        false
    }

    fn release(&mut self, now: u64) {
        self.pressed_at = None;
        self.released_at = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_noise_and_a_single_low_sample_do_not_trigger() {
        let mut d = Detector::new(456, 0);
        for (i, value) in [455, 459, 324, 456, 365, 365].into_iter().enumerate() {
            assert!(!d.update(value, 300 + i as u64 * 15));
        }
    }

    #[test]
    fn hold_counts_once_and_release_requires_two_samples() {
        let mut d = Detector::new(450, 0);
        assert!(!d.update(360, 300));
        assert!(d.update(360, 315));
        for t in [330, 345, 600, 900] {
            assert!(!d.update(324, t));
        }
        assert!(!d.update(405, 915));
        assert!(!d.update(324, 930));
        assert!(!d.update(324, 945));
        assert!(!d.update(405, 960));
        assert!(!d.update(405, 975));
        assert!(!d.update(324, 990));
        assert!(!d.update(324, 1005));
        assert!(!d.update(324, 1200));
        assert!(d.update(324, 1215));
    }

    #[test]
    fn sustained_drop_recalibrates() {
        let mut d = Detector::new(456, 0);
        assert!(!d.update(324, 300));
        assert!(d.update(324, 315));
        assert!(!d.update(324, 5400));
        assert_eq!(d.baseline(), 324);
        assert!(!d.update(324, 5700));
        assert!(!d.update(324, 5715));
    }
}
