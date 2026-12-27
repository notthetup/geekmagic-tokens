use core::{
    fmt::Write,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

mod button;
use button::Detector;
use embassy_time::{Instant, Timer};
use esp_hal::{
    Blocking,
    peripherals::{GPIO32, RTC_IO, SENS, TOUCH},
    touch::{OneShot, Touch, TouchPad},
};

pub struct Button {
    _pad: TouchPad<GPIO32<'static>, OneShot, Blocking>,
    detector: Detector,
}

impl Button {
    pub async fn new(peripheral: TOUCH<'static>, pin: GPIO32<'static>) -> Self {
        let touch = Touch::one_shot_mode(peripheral, None);
        let pad = TouchPad::new(pin, &touch);
        select_gpio32();
        let mut samples = [0; 21];
        let mut count = 0;
        for _ in 0..samples.len() {
            if let Some(value) = sample().await {
                samples[count] = value;
                count += 1;
            }
        }
        samples[..count].sort_unstable();
        Self {
            _pad: pad,
            detector: Detector::new(samples[count / 2], Instant::now().as_millis()),
        }
    }

    pub async fn tapped(&mut self) -> bool {
        let Some(value) = sample().await else {
            return false;
        };
        LAST.store(value.into(), Relaxed);
        LOW.fetch_min(value.into(), Relaxed);
        HIGH.fetch_max(value.into(), Relaxed);
        BASELINE.store(self.detector.baseline(), Relaxed);
        let tapped = self.detector.update(value, Instant::now().as_millis());
        if tapped {
            PRESSES.fetch_add(1, Relaxed);
        }
        tapped
    }
}

/// esp-hal 1.2.2's start_measurement also remuxes GPIO2, our display pin.
/// Pulse only the software trigger. TouchPad already configured GPIO32.
async fn sample() -> Option<u16> {
    let ctrl = SENS::regs().sar_touch_ctrl2();
    ctrl.modify(|_, w| w.touch_start_en().clear_bit());
    ctrl.modify(|_, w| w.touch_start_en().set_bit());
    Timer::after_millis(15).await;

    let sens = SENS::regs();
    if !sens.sar_touch_ctrl2().read().touch_meas_done().bit_is_set() {
        return None;
    }
    Some(sens.sar_touch_out5().read().touch_meas_out0().bits())
}

// Classic ESP32 swaps T8/T9 in the scan mask and result, but not the DAC.
// See ESP-IDF touch_ll_set_channel_mask and touch_ll_read_raw_data.
fn select_gpio32() {
    // Use the default charging slope and voltage references.
    RTC_IO::regs()
        .touch_pad9()
        .modify(|_, w| unsafe { w.dac().bits(4) });
    RTC_IO::regs()
        .touch_cfg()
        .modify(|_, w| unsafe { w.touch_drefh().bits(3).touch_drefl().bits(0) });
    RTC_IO::regs().xtal_32k_pad().modify(|_, w| unsafe {
        w.x32p_mux_sel()
            .set_bit()
            .x32p_fun_sel()
            .bits(0)
            .x32p_fun_ie()
            .clear_bit()
            .x32p_rue()
            .clear_bit()
            .x32p_rde()
            .clear_bit()
    });
    SENS::regs()
        .sar_touch_enable()
        .modify(|_, w| unsafe { w.touch_pad_worken().bits(1 << 8) });
}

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
