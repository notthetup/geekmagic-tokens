use alloc::{format, vec::Vec};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use crate::{
    providers,
    storage::Shared,
    usage::{self, Fail},
};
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

const ISRG: &[u8] = include_bytes!("../certs/isrg-x1.der");
const GTS: &[u8] = include_bytes!("../certs/gts-r4.der");

pub static OPENAI_AUTH: AtomicU32 = AtomicU32::new(0);
pub static CHATGPT: AtomicU32 = AtomicU32::new(0);
pub static ANTHROPIC: AtomicU32 = AtomicU32::new(0);
pub static WRONG_ROOT: AtomicU32 = AtomicU32::new(0);

#[embassy_executor::task]
pub async fn run(stack: Stack<'static>, rng: &'static mut Trng, flash: &'static Shared) {
    crate::clock::init();
    let tls = Tls::new(rng).expect("initialize TLS");
    let buffers = TcpClientState::<1, 2048, 2048>::new();
    let mut codex = providers::Codex::default();
    let mut claude_due = Instant::now();
    let mut sync_due = Instant::now();
    let mut diagnosed = false;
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

        if !diagnosed {
            for (url, ca, result) in [
                ("https://auth.openai.com/oauth/token", ISRG, &OPENAI_AUTH),
                ("https://chatgpt.com/backend-api/wham/usage", GTS, &CHATGPT),
                ("https://api.anthropic.com/api/oauth/usage", GTS, &ANTHROPIC),
                (
                    "https://api.anthropic.com/api/oauth/usage",
                    ISRG,
                    &WRONG_ROOT,
                ),
            ] {
                let code = match with_timeout(
                    Duration::from_secs(15),
                    request(stack, &tls, &buffers, url, ca),
                )
                .await
                {
                    Ok(Ok(code)) => u32::from(code),
                    Ok(Err(reqwless::Error::Tls(mbedtls_rs::SessionError::MbedTls(err))))
                        if err.code() == mbedtls_rs::sys::MBEDTLS_ERR_X509_CERT_VERIFY_FAILED =>
                    {
                        3
                    }
                    Ok(Err(err)) => {
                        esp_println::println!("HTTPS {url}: {err:?}");
                        1
                    }
                    Err(_) => 2,
                };
                result.store(code, Relaxed);
            }
            diagnosed = true;
        }
        let paused = usage::pause_remaining();
        if paused > Duration::from_ticks(0) {
            let _ = with_timeout(paused, usage::WAKE.wait()).await;
            continue;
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

async fn request(
    stack: Stack<'_>,
    tls: &Tls<'_>,
    buffers: &TcpClientState<1, 2048, 2048>,
    url: &str,
    ca: &[u8],
) -> Result<u16, reqwless::Error> {
    let tcp = TcpClient::new(stack, buffers);
    let dns = DnsSocket::new(stack);
    let cert = Certificate::new_no_copy(ca).expect("parse bundled CA");
    let config = TlsConfig::new(TlsVersion::Tls1_2, cert, None, tls.reference());
    let mut client = HttpClient::new_with_tls(&tcp, &dns, config);
    let mut request = client.request(Method::GET, url).await?;
    let mut response_buf = [0; 2048];
    Ok(request.send(&mut response_buf).await?.status.0)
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
        let result = with_timeout(Duration::from_secs(20), async {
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
        })
        .await;
        match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Err(Fail::offline(format!("HTTPS: {err:?}"))),
            Err(_) => Err(Fail::offline("HTTPS timed out")),
        }
    }
}
