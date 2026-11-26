use core::{
    fmt::Write,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use embassy_time::{Duration, Instant};

/// A touch drops the reading below `PRESS` percent of the untouched baseline;
/// it counts as released once back above `RELEASE` percent.
const PRESS: u32 = 80;
const RELEASE: u32 = 90;
/// Samples in a row needed to change state (samples are ~15 ms apart).
const CONFIRM: u8 = 2;
/// Quiet time after a release before another press counts.
const DEBOUNCE: Duration = Duration::from_millis(200);
/// A "press" longer than this is drift, not a finger: re-learn the baseline.
const STUCK: Duration = Duration::from_secs(5);

/// Readings for `GET /status`, to tune the thresholds without a serial console.
static BASELINE: AtomicU32 = AtomicU32::new(0);
static LAST: AtomicU32 = AtomicU32::new(0);
static LOW: AtomicU32 = AtomicU32::new(u32::MAX);
static HIGH: AtomicU32 = AtomicU32::new(0);
static PRESSES: AtomicU32 = AtomicU32::new(0);

/// Writes the `/status` line; the range restarts at each check.
pub fn summary(out: &mut impl Write) {
    let (low, high) = (LOW.swap(u32::MAX, Relaxed), HIGH.swap(0, Relaxed));
    let _ = writeln!(
        out,
        "touch: baseline {}, last {}, range since last check {}..{}, presses {}",
        BASELINE.load(Relaxed),
        LAST.load(Relaxed),
        if low == u32::MAX { 0 } else { low },
        high,
        PRESSES.load(Relaxed),
    );
}

pub struct Button {
    /// Untouched level, scaled by 16 so the slow average keeps its fraction.
    baseline16: u32,
    pressed_at: Option<Instant>,
    released_at: Instant,
    consecutive: u8,
}

impl Button {
    pub fn new(baseline: u16) -> Self {
        Self {
            baseline16: u32::from(baseline) * 16,
            pressed_at: None,
            released_at: Instant::now(),
            consecutive: 0,
        }
    }

    /// Feeds one sample; true on the sample that confirms a new press.
    pub fn update(&mut self, sample: u16) -> bool {
        let sample = u32::from(sample);
        let baseline = self.baseline16 / 16;
        LAST.store(sample, Relaxed);
        LOW.fetch_min(sample, Relaxed);
        HIGH.fetch_max(sample, Relaxed);
        BASELINE.store(baseline, Relaxed);

        if let Some(pressed_at) = self.pressed_at {
            if pressed_at.elapsed() > STUCK {
                self.baseline16 = sample * 16;
                self.release();
            } else if self.confirmed(sample * 100 >= baseline * RELEASE) {
                self.release();
            }
            return false;
        }
        if sample * 100 > baseline * RELEASE {
            // Clearly untouched: follow slow drift (about a second to settle).
            self.baseline16 = self.baseline16 - self.baseline16 / 64 + sample / 4;
        }
        if self.confirmed(sample * 100 <= baseline * PRESS) && self.released_at.elapsed() > DEBOUNCE {
            self.pressed_at = Some(Instant::now());
            PRESSES.fetch_add(1, Relaxed);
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

    fn release(&mut self) {
        self.pressed_at = None;
        self.released_at = Instant::now();
    }
}
