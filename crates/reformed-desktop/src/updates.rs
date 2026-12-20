//! Telling the user a newer release exists. The app asks only when the user presses 'Check for
//! updates' or has turned automatic checks on; the engine beside the app does the asking
//! (`reformed update --json`), and nothing is ever installed.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_config::loader::{atomic_write_bytes_no_follow, read_regular_file_no_follow_bounded};
use serde_json::Value;

use crate::engine::{self, Config};
use crate::proposal_review::sanitize_plain_text;

/// In the profile home: `yes` turns automatic checks on; anything else, or no file, leaves them off.
pub const PREFERENCE_FILE: &str = "desktop-update-check";
/// How often automatic checks run while the app is open, after the one at start-up.
pub const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the engine has to answer before it is killed.
pub const DEADLINE: Duration = Duration::from_secs(30);
const UNREADABLE: &str = "the engine's answer could not be read";

/// What one check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    UpToDate {
        current: String,
    },
    /// `page` is the release page, when it is one of GitHub's.
    Newer {
        version: String,
        page: Option<String>,
    },
    Failed(String),
}

impl Outcome {
    /// The About page's result line.
    pub fn message(&self) -> String {
        match self {
            Outcome::UpToDate { current } => format!("Reformed Agent {current} is up to date."),
            Outcome::Newer { version, .. } => format!("Version {version} is available."),
            Outcome::Failed(reason) => format!("The update check failed: {reason}"),
        }
    }
}

/// The update controls' state, read and changed by the screens.
#[derive(Debug, Default)]
pub struct UpdateState {
    /// Automatic checks are on.
    pub automatic: bool,
    /// A check is running.
    pub checking: bool,
    pub outcome: Option<Outcome>,
    /// Why the automatic-check setting could not be saved.
    pub save_error: Option<String>,
}

impl UpdateState {
    /// The home screen's line: only when automatic checks are on and found a newer version.
    pub fn notice(&self) -> Option<String> {
        match &self.outcome {
            Some(Outcome::Newer { version, .. }) if self.automatic => {
                Some(format!("Version {version} is available (About)."))
            }
            _ => None,
        }
    }
}

/// Runs one check; called off the paint thread.
pub type UpdateChecker = Arc<dyn Fn() -> Outcome + Send + Sync>;

/// The production checker: `reformed update --json` from the engine `config` names.
pub fn engine_checker(config: Result<Config, String>) -> UpdateChecker {
    Arc::new(move || match &config {
        Ok(config) => match engine::run_update_check(config, DEADLINE) {
            Ok(stdout) => parse_reply(&stdout),
            Err(reason) => Outcome::Failed(reason),
        },
        Err(reason) => Outcome::Failed(reason.clone()),
    })
}

/// Reads the last line `reformed update --json` printed.
pub fn parse_reply(stdout: &str) -> Outcome {
    let line = stdout.trim_end().lines().last().unwrap_or_default();
    let Ok(reply) = serde_json::from_str::<Value>(line) else {
        return Outcome::Failed(UNREADABLE.into());
    };
    let text = |key: &str| reply.get(key).and_then(Value::as_str);
    if let Some(error) = text("error") {
        return Outcome::Failed(sanitize_plain_text(error));
    }

    let (Some(current), Some(latest), Some(newer)) = (
        text("current"),
        text("latest"),
        reply.get("newer").and_then(Value::as_bool),
    ) else {
        return Outcome::Failed(UNREADABLE.into());
    };
    let comparison = hermes_core::version::parse_version(current)
        .zip(hermes_core::version::parse_version(latest))
        .map(|(installed, available)| available > installed);
    if comparison != Some(newer) {
        return Outcome::Failed(UNREADABLE.into());
    }
    if newer {
        Outcome::Newer {
            version: latest.into(),
            page: text("url").and_then(release_page),
        }
    } else {
        Outcome::UpToDate {
            current: current.into(),
        }
    }
}

/// `url` in its normal form, when it is one of this project's release pages.
pub fn release_page(url: &str) -> Option<String> {
    let repository = env!("CARGO_PKG_REPOSITORY").strip_prefix("https://github.com/")?;
    hermes_core::version::github_release_page(url, repository)
}

/// Whether automatic checks are on in `home`.
pub fn automatic_checks(home: &Path) -> bool {
    read_regular_file_no_follow_bounded(&home.join(PREFERENCE_FILE), 16)
        .is_ok_and(|read| read.content.trim() == "yes")
}

/// Turns automatic checks on or off in `home`.
pub fn save_automatic_checks(home: &Path, on: bool) -> Result<(), String> {
    let path = home.join(PREFERENCE_FILE);
    let failed = |err| format!("The setting could not be saved: {err}");
    let existing = match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && home.is_dir() => None,
        _ => Some(read_regular_file_no_follow_bounded(&path, 16).map_err(failed)?),
    };
    atomic_write_bytes_no_follow(&path, if on { b"yes\n" } else { b"no\n" }, existing)
        .map_err(failed)
}

/// How long until the next automatic check: `None` while they are off, zero when one is due.
/// `last` is when the last check of either kind started.
pub fn next_automatic_check(on: bool, last: Option<Instant>, now: Instant) -> Option<Duration> {
    on.then(|| {
        last.map_or(Duration::ZERO, |last| {
            INTERVAL.saturating_sub(now.saturating_duration_since(last))
        })
    })
}
