use alloc::{format, string::String};
use embassy_time::{Duration, Instant};
use reqwless::request::Method;
use serde::Deserialize;

use crate::{
    https::{Client, Root},
    storage::{self, CodexAuth, Shared},
    usage::{Fail, Problem, Reading, Window},
};

const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CLAUDE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

#[derive(Default)]
pub struct Codex {
    cache: Option<(CodexAuth, String)>,
}

impl Codex {
    pub async fn poll(&mut self, https: &Client<'_>, flash: &Shared) -> Result<Reading, Fail> {
        let mut auth = storage::load_codex(&mut *flash.lock().await)
            .map_err(|err| storage_error("Codex", err))?;
        if self.cache.as_ref().is_some_and(|(old, _)| *old != auth) {
            self.cache = None;
        }
        for attempt in 0..2 {
            if self.cache.is_none() {
                let (updated, access) = refresh(https, flash, auth).await?;
                auth = updated;
                self.cache = Some((auth, access));
            }
            let (saved, token) = self.cache.as_ref().unwrap();
            let bearer = format!("Bearer {token}");
            let (status, body) = https
                .request(
                    Method::GET,
                    CODEX_URL,
                    Root::Gts,
                    &[
                        ("Authorization", bearer.as_str()),
                        ("ChatGPT-Account-Id", saved.account_id.as_str()),
                        ("User-Agent", "codex-cli"),
                    ],
                    None,
                )
                .await?;
            match status {
                200 => return parse_codex(&body),
                401 | 403 if attempt == 0 => {
                    auth = self.cache.take().unwrap().0;
                }
                _ => return Err(http_error("Codex usage", status)),
            }
        }
        unreachable!()
    }
}

async fn refresh(
    https: &Client<'_>,
    flash: &Shared,
    mut auth: CodexAuth,
) -> Result<(CodexAuth, String), Fail> {
    #[derive(Deserialize)]
    struct Tokens {
        access_token: String,
        refresh_token: Option<String>,
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "client_id": CLIENT_ID, "grant_type": "refresh_token", "refresh_token": auth.refresh_token,
    }))
    .map_err(|_| Fail::offline("could not encode Codex refresh request"))?;
    let (status, body) = https
        .request(
            Method::POST,
            TOKEN_URL,
            Root::Isrg,
            &[("Content-Type", "application/json")],
            Some(&body),
        )
        .await?;
    if status != 200 {
        return Err(if status == 400 {
            Fail::new(Problem::SignInAgain, "Codex refresh rejected")
        } else {
            http_error("Codex refresh", status)
        });
    }
    let tokens: Tokens = json(&body, "Codex token")?;
    if let Some(next) = tokens.refresh_token {
        let mut flash = flash.lock().await;
        let current = storage::load_codex(&mut flash).map_err(|err| storage_error("Codex", err))?;
        if current != auth {
            return Err(Fail::offline("Codex credentials changed during refresh"));
        }
        auth.refresh_token = next;
        storage::save_codex(&mut flash, &auth).map_err(|err| storage_error("Codex", err))?;
    }
    Ok((auth, tokens.access_token))
}

pub async fn claude(https: &Client<'_>, flash: &Shared) -> Result<Reading, Fail> {
    let token = storage::load_claude(&mut *flash.lock().await)
        .map_err(|err| storage_error("Claude", err))?;
    let bearer = format!("Bearer {token}");
    let (status, body) = https
        .request(
            Method::GET,
            CLAUDE_URL,
            Root::Gts,
            &[
                ("Authorization", bearer.as_str()),
                ("anthropic-beta", "oauth-2025-04-20"),
                ("User-Agent", "claude-code/2.1.330"),
            ],
            None,
        )
        .await?;
    if status == 200 {
        parse_claude(&body)
    } else {
        Err(http_error("Claude usage", status))
    }
}

fn storage_error(provider: &str, error: esp_nvs::error::Error) -> Fail {
    let problem = match error {
        esp_nvs::error::Error::NamespaceNotFound | esp_nvs::error::Error::KeyNotFound => {
            Problem::NotSignedIn
        }
        _ => Problem::Offline,
    };
    Fail::new(problem, format!("{provider} storage: {error}"))
}

fn http_error(operation: &str, status: u16) -> Fail {
    let problem = if matches!(status, 401 | 403) {
        Problem::SignInAgain
    } else {
        Problem::Offline
    };
    Fail::new(problem, format!("{operation}: HTTP {status}"))
}

fn json<T: serde::de::DeserializeOwned>(body: &[u8], operation: &str) -> Result<T, Fail> {
    serde_json::from_slice(body).map_err(|_| Fail::offline(format!("{operation}: invalid JSON")))
}

fn parse_codex(body: &[u8]) -> Result<Reading, Fail> {
    #[derive(Deserialize)]
    struct Usage {
        rate_limit: Option<Limits>,
    }
    #[derive(Deserialize)]
    struct Limits {
        primary_window: Option<Win>,
        secondary_window: Option<Win>,
    }
    #[derive(Deserialize)]
    struct Win {
        used_percent: f64,
        reset_after_seconds: Option<u64>,
    }
    let usage: Usage = json(body, "Codex usage")?;
    let limits = usage
        .rate_limit
        .ok_or_else(|| Fail::offline("usage JSON: no rate_limit"))?;
    let now = Instant::now();
    let window = |w: Win| Window {
        used: (w.used_percent.clamp(0.0, 100.0) + 0.5) as u32,
        resets: w
            .reset_after_seconds
            .and_then(Duration::try_from_secs)
            .and_then(|d| now.checked_add(d)),
    };
    Ok(Reading {
        session: limits.primary_window.map(window),
        weekly: limits.secondary_window.map(window),
        at: now,
    })
}

fn parse_claude(body: &[u8]) -> Result<Reading, Fail> {
    #[derive(Deserialize)]
    struct Usage {
        five_hour: Option<Win>,
        seven_day: Option<Win>,
    }
    #[derive(Deserialize)]
    struct Win {
        utilization: f64,
        resets_at: Option<String>,
    }
    let usage: Usage = json(body, "Claude usage")?;
    let window = |w: Win| Window {
        used: (w.utilization.clamp(0.0, 100.0) + 0.5) as u32,
        resets: w.resets_at.as_deref().and_then(reset_instant),
    };
    Ok(Reading {
        session: usage.five_hour.map(window),
        weekly: usage.seven_day.map(window),
        at: Instant::now(),
    })
}

fn reset_instant(value: &str) -> Option<Instant> {
    let reset =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()?;
    let now = crate::clock::utc()?;
    let seconds = (reset - now).whole_seconds().max(0) as u64;
    Instant::now().checked_add(Duration::try_from_secs(seconds)?)
}
