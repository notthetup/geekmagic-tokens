use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use esp_hal::ledc::{
    LSGlobalClkSource, Ledc, LowSpeed,
    channel::{self, ChannelIFace},
    timer::{self, TimerIFace},
};
use esp_hal::{
    gpio::DriveMode,
    peripherals::{GPIO21, LEDC},
    time::Rate,
};
use static_cell::StaticCell;

pub static OVERRIDE: AtomicU32 = AtomicU32::new(0);
pub static LEVEL: AtomicU32 = AtomicU32::new(0);

pub fn setup(
    peripheral: LEDC<'static>,
    pin: GPIO21<'static>,
) -> channel::Channel<'static, LowSpeed> {
    let mut ledc = Ledc::new(peripheral);
    ledc.set_global_slow_clock(LSGlobalClkSource::APBClk);
    let mut timer = ledc.timer::<LowSpeed>(timer::Number::Timer0);
    timer
        .configure(timer::config::Config {
            duty: timer::config::Duty::Duty10Bit,
            clock_source: timer::LSClockSource::APBClk,
            frequency: Rate::from_khz(5),
        })
        .expect("configure backlight timer");
    static TIMER: StaticCell<timer::Timer<'static, LowSpeed>> = StaticCell::new();
    let mut channel = ledc.channel(channel::Number::Channel0, pin);
    channel
        .configure(channel::config::Config {
            timer: TIMER.init(timer),
            duty_pct: 0,
            drive_mode: DriveMode::PushPull,
        })
        .expect("configure backlight");
    channel
}

pub fn update(channel: &channel::Channel<'_, LowSpeed>) {
    let hour = crate::clock::utc().map(|now| (now.hour() + 8) % 24);
    let level = match (OVERRIDE.load(Relaxed), hour) {
        (n, _) if n > 0 => n.min(100),
        (_, Some(hour)) if !(7..22).contains(&hour) => 10,
        _ => 70,
    };
    if LEVEL.load(Relaxed) != level && channel.set_duty(level as u8).is_ok() {
        LEVEL.store(level, Relaxed);
    }
}
