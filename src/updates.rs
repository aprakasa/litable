//! Asks GitHub for the newest version, only when the user wants that.

use anyhow::{Context as _, Result};

use crate::i18n::tr;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROJECT_PAGE: &str = env!("CARGO_PKG_REPOSITORY");

/// The newest version if it is newer than this one.
pub fn newer() -> Result<Option<String>> {
    let latest = latest().with_context(|| tr!("update.failed"))?;
    Ok(is_newer(&latest, VERSION).then_some(latest))
}

/// Automated sessions never use the network.
#[cfg(any(test, feature = "driver"))]
#[expect(clippy::unnecessary_wraps, reason = "the real one can fail")]
fn latest() -> Result<String> {
    Ok("999.0.0".into())
}

#[cfg(not(any(test, feature = "driver")))]
fn latest() -> Result<String> {
    const LATEST: &str = "https://api.github.com/repos/aprakasa/litable/releases/latest";
    let mut response = crate::http::agent().get(LATEST).call()?;
    let status = response.status().as_u16();
    anyhow::ensure!(status == 200, "GitHub: {status}");
    let release: serde_json::Value = response.body_mut().read_json()?;
    let tag = release["tag_name"].as_str().context("GitHub: tag_name")?;
    Ok(tag.trim_start_matches('v').to_owned())
}

fn is_newer(latest: &str, current: &str) -> bool {
    let numbers = |version: &str| -> Option<Vec<u32>> {
        version.split('.').map(|part| part.parse().ok()).collect()
    };
    match (numbers(latest), numbers(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// Opens the page of the project in the browser.
pub fn open_project_page() -> Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    if !cfg!(any(test, feature = "driver")) {
        let mut browser = std::process::Command::new(program)
            .arg(PROJECT_PAGE)
            .spawn()
            .context(PROJECT_PAGE)?;
        // Collects the program when it ends.
        std::thread::spawn(move || _ = browser.wait());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_by_number() {
        for (latest, newer) in [
            ("0.10.0", true),
            ("1.0.0", true),
            ("0.9.1", true),
            ("0.9.0", false),
            ("0.8.12", false),
            ("next", false),
        ] {
            assert_eq!(is_newer(latest, "0.9.0"), newer, "{latest}");
        }
    }
}
