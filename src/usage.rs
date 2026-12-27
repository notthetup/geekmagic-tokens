use core::net::Ipv4Addr;
use embassy_time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct Window {
    pub used: u32,
    pub resets: Option<Instant>,
}

#[derive(Clone, Copy)]
pub struct Reading {
    pub session: Option<Window>,
    pub weekly: Option<Window>,
    pub at: Instant,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Problem {
    NotSignedIn,
    SignInAgain,
    Offline,
}

#[derive(Default, Clone)]
pub struct Feed {
    pub reading: Option<Reading>,
    pub problem: Option<Problem>,
    pub error: String,
}

#[derive(Default, Clone)]
pub struct State {
    pub ip: Option<Ipv4Addr>,
    pub codex: Feed,
    pub claude: Feed,
    pub version: u32,
}

use alloc::{format, string::String};
use core::cell::RefCell;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};

static STATE: critical_section::Mutex<RefCell<State>> =
    critical_section::Mutex::new(RefCell::new(State {
        ip: None,
        codex: Feed::empty(),
        claude: Feed::empty(),
        version: 0,
    }));

static PAUSED_UNTIL: critical_section::Mutex<core::cell::Cell<Instant>> =
    critical_section::Mutex::new(core::cell::Cell::new(Instant::MIN));

pub fn pause(duration: Duration, age: Duration) {
    critical_section::with(|cs| {
        PAUSED_UNTIL.borrow(cs).set(Instant::now() + duration);
        let mut state = STATE.borrow(cs).borrow_mut();
        let state = &mut *state;
        for reading in [&mut state.codex.reading, &mut state.claude.reading]
            .into_iter()
            .flatten()
        {
            reading.at = reading.at.checked_sub(age).unwrap_or(Instant::MIN);
        }
        state.version = state.version.wrapping_add(1);
    });
    WAKE.signal(());
}

pub fn pause_remaining() -> Duration {
    critical_section::with(|cs| {
        PAUSED_UNTIL
            .borrow(cs)
            .get()
            .saturating_duration_since(Instant::now())
    })
}

pub static WAKE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

pub struct Fail {
    pub problem: Problem,
    pub why: String,
}

impl Fail {
    pub fn new(problem: Problem, why: impl Into<String>) -> Self {
        Self {
            problem,
            why: why.into(),
        }
    }

    pub fn offline(why: impl Into<String>) -> Self {
        Self::new(Problem::Offline, why)
    }
}

impl Feed {
    const fn empty() -> Self {
        Self {
            reading: None,
            problem: Some(Problem::NotSignedIn),
            error: String::new(),
        }
    }

    pub fn describe(&self, name: &str) -> String {
        let mut out = format!(
            "{name} problem: {:?}\n{name} last error: {}\n",
            self.problem, self.error
        );
        if let Some(reading) = self.reading {
            out += &format!("{name} reading age: {}s\n", reading.at.elapsed().as_secs());
            for (label, window) in [("session", reading.session), ("weekly", reading.weekly)] {
                if let Some(window) = window {
                    let remaining = window.resets.map_or(0, |at| {
                        at.saturating_duration_since(Instant::now()).as_secs()
                    });
                    out += &format!(
                        "{name} {label}: {}% used, resets in {remaining}s\n",
                        window.used
                    );
                } else {
                    out += &format!("{name} {label}: n/a\n");
                }
            }
        }
        out
    }
}

pub fn snapshot() -> State {
    critical_section::with(|cs| STATE.borrow(cs).borrow().clone())
}

pub fn update(claude: bool, result: Result<Reading, Fail>) {
    critical_section::with(|cs| {
        let mut state = STATE.borrow(cs).borrow_mut();
        let feed = if claude {
            &mut state.claude
        } else {
            &mut state.codex
        };
        match result {
            Ok(reading) => {
                feed.reading = Some(reading);
                feed.problem = None;
                feed.error.clear();
            }
            Err(fail) => {
                feed.problem = Some(fail.problem);
                feed.error = fail.why;
            }
        }
        state.version = state.version.wrapping_add(1);
    });
}

pub fn version() -> u32 {
    critical_section::with(|cs| STATE.borrow(cs).borrow().version)
}
