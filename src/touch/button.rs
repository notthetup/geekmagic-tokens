/// A touch drops the reading below `PRESS` percent of the untouched baseline;
/// it counts as released once back above `RELEASE` percent.
const PRESS: u32 = 95;
const RELEASE: u32 = 98;
// Samples are ~15 ms apart. Keep presses fast, but require a stable release.
// Time spent redrawing or polling without samples does not count as idle.
const PRESS_SAMPLES: u8 = 2;
const RELEASE_SAMPLES: u8 = 14;

pub struct Detector {
    /// Untouched level, scaled by 16 so the slow average keeps its fraction.
    baseline16: u32,
    pressed: bool,
    consecutive: u8,
}

impl Detector {
    pub async fn calibrate(mut sample: impl AsyncFnMut() -> Option<u16>) -> Self {
        let mut samples = [0; 21];
        for slot in &mut samples {
            loop {
                if let Some(value) = sample().await.filter(|&v| v != 0) {
                    *slot = value;
                    break;
                }
            }
        }
        samples.sort_unstable();
        Self::new(samples[samples.len() / 2])
    }

    fn new(baseline: u16) -> Self {
        Self {
            baseline16: u32::from(baseline) * 16,
            pressed: false,
            consecutive: 0,
        }
    }

    pub fn pressed(&self) -> bool {
        self.pressed
    }

    pub fn baseline(&self) -> u32 {
        self.baseline16 / 16
    }

    /// Feeds one sample; true on the sample that confirms a new press.
    pub fn update(&mut self, sample: u16) -> bool {
        let sample = u32::from(sample);
        let baseline = self.baseline();
        if self.pressed {
            if self.confirmed(sample * 100 >= baseline * RELEASE, RELEASE_SAMPLES) {
                self.pressed = false;
            }
            return false;
        }
        if sample * 100 > baseline * RELEASE && sample * 100 <= baseline * 102 {
            // Track small idle changes without letting upward spikes skew the baseline.
            self.baseline16 = self.baseline16 - self.baseline16 / 64 + sample / 4;
        }
        if self.confirmed(sample * 100 <= baseline * PRESS, PRESS_SAMPLES) {
            self.pressed = true;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_noise_and_a_single_low_sample_do_not_trigger() {
        let mut d = Detector::new(456);
        for value in [455, 459, 324, 456, 434, 434] {
            assert!(!d.update(value));
        }
    }

    #[test]
    fn hold_counts_once_and_stable_release_allows_another_tap() {
        let mut d = Detector::new(450);
        assert!(!d.update(360));
        assert!(d.update(360));
        assert!(d.pressed());
        for _ in 0..4 {
            assert!(!d.update(324));
        }
        for _ in 0..14 {
            assert!(!d.update(441));
        }
        assert!(!d.pressed());
        assert!(!d.update(324));
        assert!(d.update(324));
    }

    #[test]
    fn brief_release_during_a_hold_does_not_retrigger() {
        let mut d = Detector::new(450);
        assert!(!d.update(320));
        assert!(d.update(320));
        // Two idle readings, then continued finger contact.
        assert!(!d.update(450));
        assert!(!d.update(450));
        for _ in 0..28 {
            assert!(!d.update(320));
        }
    }

    #[test]
    fn spikes_do_not_mask_light_taps() {
        let mut d = Detector::new(152);
        for _ in 0..10 {
            assert!(!d.update(327));
        }
        assert_eq!(d.baseline(), 152);
        assert!(!d.update(144));
        assert!(d.update(144));
        for _ in 0..14 {
            assert!(!d.update(152));
        }
        assert!(!d.pressed());
    }

    #[test]
    fn long_hold_preserves_baseline_and_allows_next_tap() {
        let mut d = Detector::new(456);
        assert!(!d.update(324));
        assert!(d.update(324));
        for _ in 0..400 {
            // About six seconds at 15 ms per sample.
            assert!(!d.update(324));
        }
        assert!(d.pressed());
        assert_eq!(d.baseline(), 456);
        for _ in 0..14 {
            assert!(!d.update(456));
        }
        assert!(!d.pressed());
        assert!(!d.update(324));
        assert!(d.update(324));
    }

    #[test]
    fn calibration_retries_missing_and_zero_samples() {
        use core::task::{Context, Poll, Waker};
        let mut readings = [None; 21]
            .into_iter()
            .chain([Some(0); 21])
            .chain([Some(152); 11])
            .chain([Some(155); 10]);
        let mut calibration =
            core::pin::pin!(Detector::calibrate(async || readings.next().unwrap()));
        let Poll::Ready(d) = calibration
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("all test samples are immediately available");
        };
        assert_eq!(d.baseline(), 152);
    }
}
