use alloc::{
    format,
    string::{String, ToString},
};
use embassy_time::{Duration, Instant};

use embedded_graphics::{
    image::{Image, ImageRaw},
    mono_font::{
        MonoTextStyle,
        ascii::{FONT_8X13, FONT_10X20},
    },
    pixelcolor::{Rgb565, raw::BigEndian},
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle},
    text::{Alignment, Baseline, Text},
};

use crate::usage::{Problem, State, Window};

const LOGO: u32 = 32;
// 32×32 big-endian RGB565, made by scripts/logo.swift from assets/*.svg.
const CODEX_LOGO: &[u8] = include_bytes!("../assets/codex.raw");
const CLAUDE_CODE_LOGO: &[u8] = include_bytes!("../assets/claude-code.raw");

#[derive(Clone, Copy)]
pub enum Screen {
    Codex,
    Claude,
}

impl Screen {
    pub fn toggle(self) -> Self {
        match self {
            Self::Codex => Self::Claude,
            Self::Claude => Self::Codex,
        }
    }
}

pub fn draw<D>(target: &mut D, screen: Screen, state: &State) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    // A strip only needs the elements whose vertical extent intersects it.
    let bounds = target.bounding_box();
    let visible = |top, bottom| {
        bounds.top_left.y < bottom && bounds.top_left.y + bounds.size.height as i32 > top
    };
    if visible(13, 45) {
        let heading = MonoTextStyle::new(&FONT_10X20, Rgb565::WHITE);
        let (title, logo) = match screen {
            Screen::Codex => ("Codex", CODEX_LOGO),
            Screen::Claude => ("Claude Code", CLAUDE_CODE_LOGO),
        };
        Text::with_baseline(title, Point::new(16, 19), heading, Baseline::Top).draw(target)?;
        let logo = ImageRaw::<Rgb565, BigEndian>::new(logo, LOGO);
        Image::new(&logo, Point::new(224 - LOGO as i32, 13)).draw(target)?;
    }
    let (feed, service, stale_after) = match screen {
        Screen::Codex => (&state.codex, "Codex", Duration::from_secs(180)),
        // Claude polls every 5 minutes, so allow a bit more than one missed poll.
        Screen::Claude => (&state.claude, "Claude", Duration::from_secs(420)),
    };
    let ip = || {
        state
            .ip
            .map_or_else(|| String::from("Connecting..."), |ip| ip.to_string())
    };
    match (&feed.reading, feed.problem) {
        (Some(reading), problem) => {
            let now = Instant::now();
            for (y, label, window) in [
                (62, "Session", reading.session),
                (129, "Weekly", reading.weekly),
            ] {
                if visible(y - 13, y + 31) {
                    usage_bar(target, y, label, window, now)?;
                }
            }
            if !visible(206, 232) {
                return Ok(());
            }
            let age = now - reading.at;
            let footer = match problem {
                Some(Problem::SignInAgain) => String::from("Sign in again"),
                _ if age > stale_after => format!(
                    "Updated {} ago",
                    span(Duration::from_secs(age.as_secs() / 60 * 60))
                ),
                _ => ip(),
            };
            footnote(target, &footer)?;
        }
        (None, problem) => {
            if visible(107, 133) {
                let offline = format!("Can't reach {service}");
                message(
                    target,
                    match problem {
                        Some(Problem::NotSignedIn) => "Not signed in",
                        Some(Problem::SignInAgain) => "Sign in again",
                        Some(Problem::Offline) => &offline,
                        None => "Loading...",
                    },
                )?;
            }
            if visible(206, 232) {
                footnote(target, &ip())?;
            }
        }
    }
    Ok(())
}

fn message<D: DrawTarget<Color = Rgb565>>(target: &mut D, text: &str) -> Result<(), D::Error> {
    let body = MonoTextStyle::new(&FONT_8X13, Rgb565::WHITE);
    Text::with_alignment(text, Point::new(120, 120), body, Alignment::Center).draw(target)?;
    Ok(())
}

fn footnote<D: DrawTarget<Color = Rgb565>>(target: &mut D, text: &str) -> Result<(), D::Error> {
    let muted = MonoTextStyle::new(&FONT_8X13, Rgb565::CSS_LIGHT_GRAY);
    Text::new(text, Point::new(16, 219), muted).draw(target)?;
    Ok(())
}

fn usage_bar<D>(
    target: &mut D,
    y: i32,
    label: &str,
    window: Option<Window>,
    now: Instant,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let text = MonoTextStyle::new(&FONT_8X13, Rgb565::WHITE);
    Text::new(label, Point::new(16, y), text).draw(target)?;
    let Some(window) = window else {
        Text::with_alignment("n/a", Point::new(223, y), text, Alignment::Right).draw(target)?;
        return Ok(());
    };
    Text::with_alignment(
        &format!("{}% used", window.used),
        Point::new(223, y),
        text,
        Alignment::Right,
    )
    .draw(target)?;

    let bar = Point::new(16, y + 9);
    Rectangle::new(bar, Size::new(208, 22))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(7, 14, 9)))
        .draw(target)?;
    Rectangle::new(bar, Size::new(208 * window.used.min(100) / 100, 22))
        .into_styled(PrimitiveStyle::with_fill(Rgb565::new(8, 38, 24)))
        .draw(target)?;

    if let Some(resets) = window.resets {
        let reset = span(resets.saturating_duration_since(now));
        let badge_width = reset.len() as u32 * 8 + 10;
        Rectangle::new(
            Point::new(220 - badge_width as i32, y + 12),
            Size::new(badge_width, 16),
        )
        .into_styled(PrimitiveStyle::with_fill(Rgb565::BLACK))
        .draw(target)?;
        Text::with_alignment(&reset, Point::new(214, y + 24), text, Alignment::Right)
            .draw(target)?;
    }
    Ok(())
}

/// Compact duration like the T3 chat badge: `4d 15h`, `4h 29m`, `12m`. Rounds up.
fn span(d: Duration) -> String {
    let m = d.as_secs().div_ceil(60);
    match (m / 1440, m / 60 % 24, m % 60) {
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}
