use core::{
    fmt::Write as _,
    sync::atomic::{AtomicU32, AtomicUsize, Ordering},
};

use embassy_futures::select::{Either, select};
use embassy_net::{Runner, Stack, tcp::TcpSocket};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::Write as _;
use esp_println::println;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config, Interface, WifiController, scan::ScanConfig,
    sta::StationConfig,
};
use heapless::{String, Vec};

use crate::{
    DRAW_MS, LAST_DRAW_S, SHOWING_CLAUDE, backlight, clock, display, ota, storage, touch, ui, usage,
};

static DROP_WIFI: Signal<CriticalSectionRawMutex, u64> = Signal::new();
static WIFI_ATTEMPTS: AtomicU32 = AtomicU32::new(0);
/// Index into `networks()` of the network in use.
static NETWORK: AtomicUsize = AtomicUsize::new(0);
/// Failed rejoins in a row after a drop before trying the other network.
const SWITCH_AFTER: u32 = 3;

/// SSID and password, baked in at build time from `.env`.
pub type Network = (&'static str, &'static str);

/// `WIFI_SSID`/`WIFI_PASS`, plus an optional `WIFI_SSID_2`/`WIFI_PASS_2`.
pub fn networks() -> Vec<Network, 2> {
    [
        (option_env!("WIFI_SSID"), option_env!("WIFI_PASS")),
        (option_env!("WIFI_SSID_2"), option_env!("WIFI_PASS_2")),
    ]
    .into_iter()
    .filter_map(|(ssid, pass)| Some((ssid.filter(|s| !s.is_empty())?, pass?)))
    .collect()
}

pub fn station((ssid, password): Network) -> Config {
    Config::Station(
        StationConfig::default()
            .with_ssid(ssid.try_into().expect("SSID too long"))
            .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
                password.try_into().expect("invalid Wi-Fi password"),
            )),
    )
}

#[embassy_executor::task]
pub async fn network(mut runner: Runner<'static, Interface>) {
    runner.run().await;
}

/// Joins `networks[0]` (the controller's initial config) or whichever known network is strongest.
/// Until the first join it alternates on every failure; after a drop it gives the current
/// network `SWITCH_AFTER` tries first.
#[embassy_executor::task]
pub async fn connect(mut controller: WifiController<'static>, networks: Vec<Network, 2>) {
    let mut index = strongest(&mut controller, &networks).await.unwrap_or(0);
    let (mut configured, mut fails, mut joined) = (0, 0, false);
    loop {
        if index != configured {
            match controller.set_config(&station(networks[index])) {
                Ok(()) => configured = index,
                Err(err) => println!("Wi-Fi switch: {err:?}"),
            }
        }
        NETWORK.store(configured, Ordering::Relaxed);
        WIFI_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
        match controller.connect_async().await {
            Ok(_) => {
                (fails, joined) = (0, true);
                usage::WAKE.signal(());
                if let Either::Second(seconds) =
                    select(controller.wait_for_disconnect_async(), DROP_WIFI.wait()).await
                {
                    let _ = controller.disconnect_async().await;
                    Timer::after_secs(seconds).await;
                    continue;
                }
            }
            Err(err) => {
                println!("Wi-Fi {}: {err:?}", networks[configured].0);
                fails += 1;
                let switch_after = if joined { SWITCH_AFTER } else { 1 };
                if fails % switch_after == 0 {
                    index = (index + 1) % networks.len();
                }
            }
        }
        Timer::after_secs(3).await;
    }
}

/// Index of the known network with the strongest signal, if a scan finds any.
async fn strongest(controller: &mut WifiController<'_>, networks: &[Network]) -> Option<usize> {
    if networks.len() < 2 {
        return None;
    }
    let seen = controller
        .scan_async(&ScanConfig::default())
        .await
        .map_err(|err| println!("Wi-Fi scan: {err:?}"))
        .ok()?;
    seen.iter()
        .filter_map(|ap| {
            let index = networks.iter().position(|n| n.0 == ap.ssid.as_str())?;
            Some((index, ap.signal_strength))
        })
        .max_by_key(|&(_, rssi)| rssi)
        .map(|(index, _)| index)
}

#[embassy_executor::task]
pub async fn server(stack: Stack<'static>, flash: &'static storage::Shared) {
    stack.wait_config_up().await;
    let app_offset = match ota::confirm_boot(&mut *flash.lock().await) {
        Ok(offset) => Some(offset),
        Err(err) => {
            println!("OTA: {err}");
            None
        }
    };
    // A connected socket stops listening until its response is acknowledged.
    embassy_futures::join::join(
        worker::<8192, 4096>(stack, flash, app_offset),
        worker::<2048, 1536>(stack, flash, app_offset),
    )
    .await;
}

async fn worker<const RX: usize, const TX: usize>(
    stack: Stack<'static>,
    flash: &'static storage::Shared,
    app_offset: Option<u32>,
) {
    let (mut rx, mut tx) = ([0; RX], [0; TX]);
    loop {
        stack.wait_config_up().await;
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(3)));
        if socket.accept(80).await.is_err() {
            Timer::after_millis(100).await;
            continue;
        }
        let reboot = serve(&mut socket, flash, stack, app_offset).await;
        socket.close();
        let _ = socket.flush().await;
        if reboot {
            Timer::after_millis(250).await;
            esp_hal::system::software_reset();
        }
    }
}

async fn serve(
    socket: &mut TcpSocket<'_>,
    flash: &storage::Shared,
    stack: Stack<'_>,
    app_offset: Option<u32>,
) -> bool {
    let mut buffer = [0; 1024];
    let mut len = 0;
    let mut headers = [httparse::EMPTY_HEADER; 16];
    let mut request = httparse::Request::new(&mut headers);
    let end = loop {
        match socket.read(&mut buffer[len..]).await {
            Ok(n) if n > 0 => len += n,
            _ => return false,
        }
        // Parse only after all headers arrive, keeping the initial body bytes.
        if let Some(end) = buffer[..len].windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        if len == buffer.len() {
            reply(socket, "431 Request Header Fields Too Large", "").await;
            return false;
        }
    };
    if request.parse(&buffer[..end]) != Ok(httparse::Status::Complete(end)) {
        reply(socket, "400 Bad Request", "").await;
        return false;
    }

    // Reject overlapping mutations, including the interval before an OTA reboot.
    static WRITER: embassy_sync::mutex::Mutex<CriticalSectionRawMutex, bool> =
        embassy_sync::mutex::Mutex::new(false);
    let mut writer = if request.method == Some("POST") {
        match WRITER.try_lock() {
            Ok(guard) if !*guard => Some(guard),
            _ => {
                reply(
                    socket,
                    "503 Service Unavailable",
                    "Another update is in progress\n",
                )
                .await;
                return false;
            }
        }
    } else {
        None
    };

    match (request.method, request.path) {
        (Some("GET"), Some("/debug/touch.csv")) => {
            if authorized(&request) {
                reply(socket, "200 OK", &touch::trace()).await;
            } else {
                reply(socket, "403 Forbidden", "").await;
            }
        }
        (Some("GET"), Some("/status")) => {
            let mut body = alloc::string::String::new();
            if let Some(offset) = app_offset {
                let _ = writeln!(body, "app offset: {offset:#x}");
            }
            // ChipPowerOn covers both a power cycle and a supply dip deep enough to reset the chip.
            let _ = writeln!(body, "reset reason: {:?}", esp_hal::system::reset_reason());
            let _ = write!(
                body,
                "geekmagic-tokens (esp-hal)\nscreen: {}\nbrightness: {}%\n",
                if SHOWING_CLAUDE.load(Ordering::Relaxed) {
                    "Claude"
                } else {
                    "Codex"
                },
                backlight::LEVEL.load(Ordering::Relaxed),
            );
            touch::summary(&mut body);
            let _ = writeln!(body, "clock: {}", clock::utc().is_some());
            let _ = writeln!(
                body,
                "max HTTPS poll: {} ms",
                crate::https::MAX_POLL_MS.load(Ordering::Relaxed)
            );
            let _ = writeln!(
                body,
                "heap: {} used, {} free",
                esp_alloc::HEAP.used(),
                esp_alloc::HEAP.free()
            );
            let state = usage::snapshot();
            let uptime = Instant::now().as_secs() as u32;
            let _ = writeln!(
                body,
                "uptime: {uptime}s\nlast redraw: {}s ago, took {} ms (max {} ms)\nwifi: {}, {} attempt(s)\npolls: {}",
                uptime.saturating_sub(LAST_DRAW_S.load(Ordering::Relaxed)),
                DRAW_MS.load(Ordering::Relaxed),
                crate::MAX_DRAW_MS.load(Ordering::Relaxed),
                networks()
                    .get(NETWORK.load(Ordering::Relaxed))
                    .map_or("?", |n| n.0),
                WIFI_ATTEMPTS.load(Ordering::Relaxed),
                state.version
            );
            body += &state.codex.describe("codex");
            body += &state.claude.describe("claude");
            reply(socket, "200 OK", &body).await;
        }
        (Some("GET"), Some("/debug/screen.bmp")) => {
            let mut state = usage::snapshot();
            state.ip = stack.config_v4().map(|cfg| cfg.address.address());
            let screen = if SHOWING_CLAUDE.load(Ordering::Relaxed) {
                ui::Screen::Claude
            } else {
                ui::Screen::Codex
            };
            let mut header = String::<160>::new();
            let _ = write!(
                header,
                "HTTP/1.1 200 OK\r\nContent-Type: image/bmp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                display::BMP_SIZE
            );
            if socket.write_all(header.as_bytes()).await.is_ok() {
                let _ = display::write_bmp(socket, screen, &state).await;
            }
        }
        (Some("POST"), Some(path)) if path.starts_with("/debug/drop?secs=") => {
            if !authorized(&request) {
                reply(socket, "403 Forbidden", "").await;
            } else if let Ok(seconds @ 1..=300) = path["/debug/drop?secs=".len()..].parse() {
                reply(socket, "200 OK", "Disconnect queued\n").await;
                let _ = socket.flush().await;
                DROP_WIFI.signal(seconds);
            } else {
                reply(socket, "400 Bad Request", "expected secs from 1 to 300\n").await;
            }
        }
        (Some("POST"), Some(path)) if path.starts_with("/debug/pause?") => {
            if !authorized(&request) {
                reply(socket, "403 Forbidden", "").await;
            } else {
                let query = &path["/debug/pause?".len()..];
                let seconds = parameter(query, "secs").unwrap_or(0).min(86_400);
                let age = parameter(query, "age").unwrap_or(0).min(86_400);
                usage::pause(Duration::from_secs(seconds), Duration::from_secs(age));
                reply(socket, "200 OK", "Polling schedule updated\n").await;
            }
        }
        (Some("POST"), Some(path @ ("/auth" | "/auth/claude"))) => {
            if !authorized(&request) {
                reply(socket, "403 Forbidden", "").await;
                return false;
            }
            let Some(length) = content_length(&request).filter(|n| (1..=8192).contains(n)) else {
                reply(socket, "400 Bad Request", "invalid auth body length\n").await;
                return false;
            };
            let mut body = alloc::vec![0; length];
            let initial = &buffer[end..len];
            if initial.len() > length || !continue_upload(socket, &request).await {
                return false;
            }
            body[..initial.len()].copy_from_slice(initial);
            let mut offset = initial.len();
            while offset < length {
                match socket.read(&mut body[offset..]).await {
                    Ok(n) if n > 0 => offset += n,
                    _ => return false,
                }
            }
            match storage::provision(&mut *flash.lock().await, path == "/auth/claude", &body) {
                Ok(()) => {
                    usage::WAKE.signal(());
                    reply(socket, "200 OK", "Credentials saved\n").await;
                }
                Err(err) => reply(socket, "400 Bad Request", err).await,
            }
        }
        (Some("POST"), Some("/update")) => {
            if !authorized(&request) {
                reply(socket, "403 Forbidden", "").await;
                return false;
            }
            let Some(length) = content_length(&request) else {
                reply(
                    socket,
                    "400 Bad Request",
                    "expected a fixed-length upload\n",
                )
                .await;
                return false;
            };
            socket.set_timeout(Some(Duration::from_secs(30)));
            if !continue_upload(socket, &request).await {
                return false;
            }
            match ota::upload(&mut *flash.lock().await, socket, length, &buffer[end..len]).await {
                Ok(()) => {
                    **writer.as_mut().unwrap() = true;
                    reply(socket, "200 OK", "Update verified, restarting\n").await;
                    return true;
                }
                Err(err) => {
                    println!("OTA: {err}");
                    reply(socket, "400 Bad Request", err).await;
                }
            }
        }
        (Some("POST"), Some(path)) if path.starts_with("/debug/brightness?percent=") => {
            if !authorized(&request) {
                reply(socket, "403 Forbidden", "").await;
            } else if let Ok(percent @ 0..=100) = path["/debug/brightness?percent=".len()..].parse()
            {
                backlight::OVERRIDE.store(percent, Ordering::Relaxed);
                reply(socket, "200 OK", "Brightness override updated\n").await;
            } else {
                reply(
                    socket,
                    "400 Bad Request",
                    "expected percent from 0 to 100\n",
                )
                .await;
            }
        }
        _ => reply(socket, "404 Not Found", "").await,
    }
    false
}

fn parameter(query: &str, name: &str) -> Option<u64> {
    query
        .split('&')
        .filter_map(|item| item.split_once('='))
        .find_map(|(key, value)| {
            if key == name {
                value.parse().ok()
            } else {
                None
            }
        })
}

fn content_length(request: &httparse::Request<'_, '_>) -> Option<usize> {
    if request
        .headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("Transfer-Encoding"))
    {
        return None;
    }
    core::str::from_utf8(header(request, "Content-Length")?)
        .ok()?
        .parse()
        .ok()
}

async fn continue_upload(socket: &mut TcpSocket<'_>, request: &httparse::Request<'_, '_>) -> bool {
    !header(request, "Expect").is_some_and(|value| value.eq_ignore_ascii_case(b"100-continue"))
        || socket
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .is_ok()
}

fn authorized(request: &httparse::Request<'_, '_>) -> bool {
    let token = header(request, "X-Device-Token");
    option_env!("DEVICE_TOKEN")
        .is_some_and(|expected| !expected.is_empty() && token == Some(expected.as_bytes()))
}

fn header<'a>(request: &httparse::Request<'_, 'a>, name: &str) -> Option<&'a [u8]> {
    let mut matches = request
        .headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let value = matches.next()?.value;
    matches.next().is_none().then_some(value)
}

async fn reply(socket: &mut TcpSocket<'_>, status: &str, body: &str) {
    let mut header = String::<160>::new();
    let _ = write!(
        header,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len(),
    );
    if socket.write_all(header.as_bytes()).await.is_ok() {
        let _ = socket.write_all(body.as_bytes()).await;
    }
}
