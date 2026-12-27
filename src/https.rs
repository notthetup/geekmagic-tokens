use crate::{
    providers,
    storage::Shared,
    usage::{self, Fail},
};
use alloc::{format, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_net::{
    Stack,
    dns::DnsSocket,
    tcp::client::{TcpClient, TcpClientState},
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_hal::rng::{Rng, Trng};
use mbedtls_rs::Tls;
use reqwless::{
    Certificate, TlsVersion,
    client::{HttpClient, TlsConfig},
    request::{Method, RequestBuilder},
};

/// Longest single HTTPS future poll since boot, excluding time waiting for I/O.
pub static MAX_POLL_MS: AtomicU32 = AtomicU32::new(0);

const ISRG: &[u8] = include_bytes!("../certs/isrg-x1.der");
const GTS: &[u8] = include_bytes!("../certs/gts-r4.der");

#[embassy_executor::task]
pub async fn run(stack: Stack<'static>, rng: &'static mut Trng, flash: &'static Shared) {
    crate::clock::init();
    let tls = Tls::new(rng).expect("initialize TLS");
    let buffers = TcpClientState::<1, 2048, 2048>::new();
    let mut codex = providers::Codex::default();
    let mut claude_due = Instant::now();
    let mut sync_due = Instant::now();
    loop {
        stack.wait_config_up().await;
        let rng = Rng::new();
        let nonce = (u64::from(rng.random()) << 32) | u64::from(rng.random());
        if sync_due <= Instant::now()
            && matches!(
                with_timeout(Duration::from_secs(12), crate::clock::sync(stack, nonce)).await,
                Ok(Ok(()))
            )
        {
            sync_due = Instant::now() + Duration::from_secs(300);
        }
        if crate::clock::utc().is_none() {
            Timer::after_secs(10).await;
            continue;
        }

        let paused = usage::pause_remaining();
        if paused > Duration::from_ticks(0) {
            let _ = with_timeout(paused, usage::WAKE.wait()).await;
            continue;
        }
        // This cycle handles a pending join or credential change. Leave wakes
        // raised during the requests for the wait below.
        if usage::WAKE.try_take().is_some() {
            claude_due = Instant::now();
        }
        let client = Client {
            stack,
            tls: &tls,
            buffers: &buffers,
        };
        usage::update(false, codex.poll(&client, flash).await);
        if Instant::now() >= claude_due && usage::pause_remaining().as_ticks() == 0 {
            usage::update(true, providers::claude(&client, flash).await);
            claude_due = Instant::now() + Duration::from_secs(300);
        }
        if with_timeout(Duration::from_secs(60), usage::WAKE.wait())
            .await
            .is_ok()
        {
            claude_due = Instant::now();
        }
    }
}

#[derive(Clone, Copy)]
pub enum Root {
    Isrg,
    Gts,
}

pub struct Client<'a> {
    stack: Stack<'a>,
    tls: &'a Tls<'static>,
    buffers: &'a TcpClientState<1, 2048, 2048>,
}

impl Client<'_> {
    pub async fn request(
        &self,
        method: Method,
        url: &str,
        root: Root,
        headers: &[(&str, &str)],
        data: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), Fail> {
        let mut request = core::pin::pin!(async {
            let tcp = TcpClient::new(self.stack, self.buffers);
            let dns = DnsSocket::new(self.stack);
            let ca = match root {
                Root::Isrg => ISRG,
                Root::Gts => GTS,
            };
            let config = TlsConfig::new(
                TlsVersion::Tls1_2,
                Certificate::new_no_copy(ca).expect("parse bundled CA"),
                None,
                self.tls.reference(),
            );
            let mut client = HttpClient::new_with_tls(&tcp, &dns, config);
            let mut request = client
                .request(method, url)
                .await?
                .headers(headers)
                .body(data.unwrap_or_default());
            let mut buffer = alloc::vec![0; 8192];
            let response = request.send(&mut buffer).await?;
            let status = response.status.0;
            let length = response.body().read_to_end().await?.len();
            buffer.truncate(length);
            Ok::<_, reqwless::Error>((status, buffer))
        });
        // TLS and display share a cooperative executor. A handshake step can take
        // seconds. Defer it until the last strip, even for an in-flight request.
        let between_frames = core::future::poll_fn(|cx| {
            if crate::DRAWING.load(Ordering::Relaxed) {
                cx.waker().wake_by_ref();
                return core::task::Poll::Pending;
            }
            let start = Instant::now();
            let result = request.as_mut().poll(cx);
            MAX_POLL_MS.fetch_max(start.elapsed().as_millis() as u32, Ordering::Relaxed);
            result
        });
        match with_timeout(Duration::from_secs(20), between_frames).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Err(Fail::offline(format!("HTTPS: {err:?}"))),
            Err(_) => Err(Fail::offline("HTTPS timed out")),
        }
    }
}
