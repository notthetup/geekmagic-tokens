use core::cell::Cell;

use embassy_net::{
    IpEndpoint, Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant, with_timeout};
use mbedtls_rs::sys::{
    hook::timer::{MbedtlsTimer, hook_timer},
    hook::wall_clock::{MbedtlsWallClock, hook_wall_clock},
    mbedtls_ms_time_t, tm,
};
use time::OffsetDateTime;

static CLOCK: critical_section::Mutex<Cell<Option<(i64, Instant)>>> =
    critical_section::Mutex::new(Cell::new(None));

struct WallClock;

impl MbedtlsTimer for WallClock {
    fn now(&self) -> mbedtls_ms_time_t {
        Instant::now().as_millis() as mbedtls_ms_time_t
    }
}

impl MbedtlsWallClock for WallClock {
    fn instant(&self) -> Option<tm> {
        let now = utc()?;
        Some(tm {
            tm_sec: now.second().into(),
            tm_min: now.minute().into(),
            tm_hour: now.hour().into(),
            tm_mday: now.day().into(),
            tm_mon: i32::from(u8::from(now.month())) - 1,
            tm_year: now.year() - 1900,
            tm_wday: now.weekday().number_days_from_sunday().into(),
            tm_yday: i32::from(now.ordinal()) - 1,
            tm_isdst: 0,
        })
    }
}

pub fn utc() -> Option<OffsetDateTime> {
    let (unix, received) = critical_section::with(|cs| CLOCK.borrow(cs).get())?;
    OffsetDateTime::from_unix_timestamp(unix + received.elapsed().as_secs() as i64).ok()
}

pub fn init() {
    // Install both clocks before TLS is initialized.
    unsafe {
        hook_timer(Some(&WallClock));
        hook_wall_clock(Some(&WallClock));
    }
}

pub async fn sync(stack: Stack<'_>, nonce: u64) -> Result<(), ()> {
    let dns = stack
        .dns_query("time.cloudflare.com", DnsQueryType::A)
        .await
        .map_err(|_| ())?;
    let peer = IpEndpoint::new(*dns.first().ok_or(())?, 123);
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 1], [PacketMetadata::EMPTY; 1]);
    let (mut rx, mut tx) = ([0; 256], [0; 48]);
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(0).map_err(|_| ())?;
    let mut request = [0; 48];
    request[0] = 0x23; // NTP v4, client.
    request[40..48].copy_from_slice(&nonce.to_be_bytes());
    socket.send_to(&request, peer).await.map_err(|_| ())?;
    let mut reply = [0; 256];
    let (n, meta) = with_timeout(Duration::from_secs(5), socket.recv_from(&mut reply))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    if n < 48
        || meta.endpoint != peer
        || reply[0] >> 6 == 3
        || (reply[0] & 7) != 4
        || !(1..=15).contains(&reply[1])
        || reply[24..32] != request[40..48]
        || reply[40..48] == [0; 8]
    {
        return Err(());
    }
    let seconds = i64::from(u32::from_be_bytes(reply[40..44].try_into().unwrap()));
    let unix = seconds - 2_208_988_800;
    // The next NTP era begins in February 2036.
    let unix = if unix < 0 { unix + (1_i64 << 32) } else { unix };
    if unix < 1_735_689_600 {
        return Err(());
    }
    critical_section::with(|cs| CLOCK.borrow(cs).set(Some((unix, Instant::now()))));
    Ok(())
}
