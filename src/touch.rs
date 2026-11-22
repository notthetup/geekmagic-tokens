use embassy_time::{Duration, Instant};

pub struct Button {
    baseline: u32,
    pressed_at: Option<Instant>,
    consecutive: u8,
}

impl Button {
    pub fn new(baseline: u16) -> Self {
        Self {
            baseline: u32::from(baseline),
            pressed_at: None,
            consecutive: 0,
        }
    }

    pub fn update(&mut self, sample: u16) -> bool {
        let sample = u32::from(sample);
        let changed = if self.pressed_at.is_some() {
            sample * 100 >= self.baseline * 90
        } else {
            sample * 100 <= self.baseline * 80
        };
        if !changed {
            self.consecutive = 0;
            return false;
        }
        self.consecutive += 1;
        if self.consecutive < 3 {
            return false;
        }
        self.consecutive = 0;
        if let Some(pressed_at) = self.pressed_at.take() {
            pressed_at.elapsed() < Duration::from_millis(600)
        } else {
            self.pressed_at = Some(Instant::now());
            false
        }
    }
}
