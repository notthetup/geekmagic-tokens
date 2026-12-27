/// A touch drops the reading below `PRESS` percent of the untouched baseline;
/// it counts as released once back above `RELEASE` percent.
const PRESS: u32 = 95;
const RELEASE: u32 = 98;
// Samples are ~15 ms apart. Keep presses fast, but require a stable release.
// Time spent redrawing or polling without samples does not count as idle.
const PRESS_SAMPLES: u8 = 2;
const RELEASE_SAMPLES: u8 = 14;
/// A "press" longer than this is drift, not a finger: re-learn the baseline.
const STUCK_MS: u64 = 5000;

pub struct Detector {
    /// Untouched level, scaled by 16 so the slow average keeps its fraction.
    baseline16: u32,
    pressed_at: Option<u64>,
    consecutive: u8,
}

impl Detector {
    pub fn new(baseline: u16) -> Self {
        Self {
            baseline16: u32::from(baseline) * 16,
            pressed_at: None,
            consecutive: 0,
        }
    }

    pub fn pressed(&self) -> bool {
        self.pressed_at.is_some()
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
                self.release();
            } else if self.confirmed(sample * 100 >= baseline * RELEASE, RELEASE_SAMPLES) {
                self.release();
            }
            return false;
        }
        if sample * 100 > baseline * RELEASE && sample * 100 <= baseline * 102 {
            // Track small idle changes without letting upward spikes skew the baseline.
            self.baseline16 = self.baseline16 - self.baseline16 / 64 + sample / 4;
        }
        if self.confirmed(sample * 100 <= baseline * PRESS, PRESS_SAMPLES) {
            self.pressed_at = Some(now);
            return true;
        }
        false
    }

    fn confirmed(&mut self, condition: bool, required: u8) -> bool {
        self.consecutive = if condition { self.consecutive + 1 } else { 0 };
        if self.consecutive >= required {
            self.consecutive = 0;
            return true;
        }
        false
    }

    fn release(&mut self) {
        self.pressed_at = None;
        self.consecutive = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_noise_and_a_single_low_sample_do_not_trigger() {
        let mut d = Detector::new(456);
        for (i, value) in [455, 459, 324, 456, 434, 434].into_iter().enumerate() {
            assert!(!d.update(value, 300 + i as u64 * 15));
        }
    }

    #[test]
    fn hold_counts_once_and_stable_release_allows_another_tap() {
        let mut d = Detector::new(450);
        assert!(!d.update(360, 300));
        assert!(d.update(360, 315));
        assert!(d.pressed());
        for t in [330, 345, 600, 900] {
            assert!(!d.update(324, t));
        }
        for t in (915..1125).step_by(15) {
            assert!(!d.update(441, t));
        }
        assert!(!d.pressed());
        assert!(!d.update(324, 1125));
        assert!(d.update(324, 1140));
    }

    #[test]
    fn brief_release_during_a_hold_does_not_retrigger() {
        let mut d = Detector::new(450);
        assert!(!d.update(320, 300));
        assert!(d.update(320, 315));
        // Redraw, two idle readings, then continued finger contact.
        assert!(!d.update(450, 450));
        assert!(!d.update(450, 465));
        for t in (480..900).step_by(15) {
            assert!(!d.update(320, t), "second press at {t} ms");
        }
    }

    #[test]
    fn spikes_do_not_mask_light_taps() {
        let mut d = Detector::new(152);
        for t in (0..150).step_by(15) {
            assert!(!d.update(327, t));
        }
        assert_eq!(d.baseline(), 152);
        assert!(!d.update(144, 150));
        assert!(d.update(144, 165));
        for t in (180..390).step_by(15) {
            assert!(!d.update(152, t));
        }
        assert!(!d.pressed());
    }

    #[test]
    fn sustained_drop_recalibrates() {
        let mut d = Detector::new(456);
        assert!(!d.update(324, 300));
        assert!(d.update(324, 315));
        assert!(!d.update(324, 5400));
        assert_eq!(d.baseline(), 324);
        assert!(!d.update(324, 5700));
        assert!(!d.update(324, 5715));
    }
}
