#![no_std]
#![no_main]

extern crate alloc;

mod backlight;
mod clock;
mod display;
mod https;
mod net;
mod ota;
mod providers;
mod storage;
mod touch;
mod ui;
mod usage;

use core::{
    panic::PanicInfo,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use embassy_executor::Spawner;
use embassy_net::StackResources;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::{
    gpio::{Level, Output, OutputConfig},
    rng::{Rng, Trng, TrngSource},
    spi::{
        Mode,
        master::{Config as SpiConfig, Spi},
    },
    time::Rate,
    timer::timg::TimerGroup,
    touch::{Touch, TouchPad},
};
use esp_println::println;
use esp_radio::wifi::{ControllerConfig, Interface, WifiController};
use esp_storage::FlashStorage;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("{info}");
    loop {
        core::hint::spin_loop();
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);
    esp_alloc::heap_allocator!(size: 64 * 1024);
    let timers = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timers.timer0, peripherals.FROM_CPU_INTR0);

    let _entropy = TrngSource::new(peripherals.RNG, peripherals.ADC1);
    let networks = net::networks();
    let stack = if let Some(&first) = networks.first() {
        let controller = WifiController::new(
            peripherals.WIFI,
            ControllerConfig::default().with_initial_config(net::station(first)),
        )
        .expect("initialize Wi-Fi");
        static RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();
        let rng = Rng::new();
        let seed = u64::from(rng.random()) << 32 | u64::from(rng.random());
        let (stack, runner) = embassy_net::new(
            Interface::station(),
            embassy_net::Config::dhcpv4(Default::default()),
            RESOURCES.init(StackResources::new()),
            seed,
        );
        spawner.spawn(net::network(runner).unwrap());
        spawner.spawn(net::connect(controller, networks).unwrap());
        static FLASH: StaticCell<storage::Shared> = StaticCell::new();
        let flash: &'static storage::Shared = FLASH.init(storage::Shared::new(
            FlashStorage::new(peripherals.FLASH).multicore_auto_park(),
        ));
        spawner.spawn(net::server(stack, flash).unwrap());
        static TRNG: StaticCell<Trng> = StaticCell::new();
        spawner.spawn(https::run(stack, TRNG.init(Trng::try_new().unwrap()), flash).unwrap());
        Some(stack)
    } else {
        None
    };

    let spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(20))
            .with_mode(Mode::_3),
    )
    .expect("configure display SPI")
    .with_sck(peripherals.GPIO18)
    .with_mosi(peripherals.GPIO23)
    .into_async();
    let mut display = display::Display::new(
        spi,
        Output::new(peripherals.GPIO3, Level::High, OutputConfig::default()),
        Output::new(peripherals.GPIO2, Level::Low, OutputConfig::default()),
        Output::new(peripherals.GPIO4, Level::Low, OutputConfig::default()),
    )
    .await
    .expect("initialize display");
    let pwm = backlight::setup(peripherals.LEDC, peripherals.GPIO21);
    backlight::update(&pwm);

    let touch = Touch::continuous_mode(peripherals.TOUCH, None);
    let mut pad = TouchPad::new(peripherals.GPIO32, &touch);
    let mut samples = [0; 21];
    for sample in &mut samples {
        Timer::after_millis(15).await;
        *sample = pad.read();
    }
    samples.sort_unstable();
    let mut button = touch::Button::new(samples[samples.len() / 2]);
    let mut screen = ui::Screen::Codex;
    let mut last_ip = None;
    let mut last_version = 0;
    let mut last_draw: Option<Instant> = None;
    let mut shown_at = Instant::now();
    loop {
        // Screens alternate on a timer; a tap switches early and restarts it.
        let switch = button.update(pad.read()) || shown_at.elapsed() >= CYCLE;
        if switch {
            screen = screen.toggle();
            shown_at = Instant::now();
        }
        let ip = stack
            .and_then(|stack| stack.config_v4())
            .map(|cfg| cfg.address.address());
        let version = usage::version();
        if switch
            || ip != last_ip
            || version != last_version
            || last_draw.is_none_or(|at| at.elapsed().as_secs() >= 30)
        {
            let mut state = usage::snapshot();
            state.ip = ip;
            last_ip = ip;
            last_version = state.version;
            let started = Instant::now();
            let result = display.draw(screen, &state).await;
            // Touch isn't sampled while this runs.
            DRAW_MS.store(started.elapsed().as_millis() as u32, Ordering::Relaxed);
            if let Err(err) = result {
                println!("display: {err:?}");
            } else {
                SHOWING_CLAUDE.store(matches!(screen, ui::Screen::Claude), Ordering::Relaxed);
            }
            last_draw = Some(Instant::now());
            LAST_DRAW_S.store(Instant::now().as_secs() as u32, Ordering::Relaxed);
        }
        backlight::update(&pwm);
        Timer::after_millis(15).await;
    }
}

/// How long each screen stays up before the other one replaces it.
const CYCLE: Duration = Duration::from_secs(15);

pub(crate) static LAST_DRAW_S: AtomicU32 = AtomicU32::new(0);
pub(crate) static SHOWING_CLAUDE: AtomicBool = AtomicBool::new(false);
pub(crate) static DRAW_MS: AtomicU32 = AtomicU32::new(0);
