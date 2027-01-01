//! Whether a newer release exists. One request to the project's public
//! release feed, on the user's click or — while the setting is on — once a
//! day at start. Nothing is downloaded and nothing installs itself: the
//! answer is a version and the address of its release page.

use std::time::Duration;

use serde::Serialize;

const LATEST: &str = "https://api.github.com/repos/Test0rMaik/NornStudio/releases/latest";
const RELEASES: &str = "https://github.com/Test0rMaik/NornStudio/releases/tag/";
const USER_AGENT: &str = concat!("NornStudio/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(10);
/// A release document is a few kilobytes.
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Debug, PartialEq)]
pub struct UpdateInfo {
    current: String,
    latest: String,
    newer: bool,
    /// The release page, built here from the version — never an address
    /// taken from the answer.
    url: String,
}

/// `1.2.3`, with or without a leading `v`. Anything else (a pre-release, a
/// tag of another shape) is no version to offer.
fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let plain = version.strip_prefix('v').unwrap_or(version);
    let mut parts = plain.split('.');
    let mut next = || {
        let part = parts.next()?;
        (!part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let parsed = (next()?, next()?, next()?);
    parts.next().is_none().then_some(parsed)
}

fn compare(current: &str, tag: &str) -> Result<UpdateInfo, String> {
    let latest = parse(tag).ok_or("the release feed names no version")?;
    let mine = parse(current).ok_or("this build has no plain version")?;
    Ok(UpdateInfo {
        current: current.to_string(),
        latest: format!("{}.{}.{}", latest.0, latest.1, latest.2),
        newer: latest > mine,
        url: format!("{RELEASES}{tag}"),
    })
}

#[tauri::command]
pub async fn update_check() -> Result<UpdateInfo, String> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let response = client
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("the release feed did not answer: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the release feed answered with HTTP {}",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err("the release feed answered with too much".to_string());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("the release feed did not answer: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("the release feed answered with too much".to_string());
    }
    let doc: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "the release feed answered with no JSON")?;
    let tag = doc
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or("the release feed names no version")?;
    compare(env!("CARGO_PKG_VERSION"), tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_versions_count() {
        assert_eq!(parse("0.41.1"), Some((0, 41, 1)));
        assert_eq!(parse("v1.2.3"), Some((1, 2, 3)));
        for odd in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "1.2.x",
            "1..3",
            "v",
            "1.2.3/../../x",
            "1.2.99999999999999999999",
        ] {
            assert_eq!(parse(odd), None, "{odd}");
        }
    }

    #[test]
    fn a_higher_version_is_newer_and_gets_its_release_page() {
        let info = compare("0.41.1", "v0.42.0").unwrap();
        assert!(info.newer);
        assert_eq!(info.latest, "0.42.0");
        assert_eq!(
            info.url,
            "https://github.com/Test0rMaik/NornStudio/releases/tag/v0.42.0"
        );
        // By number, not by text.
        assert!(compare("0.9.0", "0.10.0").unwrap().newer);
        assert!(!compare("0.41.1", "v0.41.1").unwrap().newer);
        assert!(!compare("0.41.1", "0.40.9").unwrap().newer);
    }

    #[test]
    fn a_tag_that_is_no_version_is_refused() {
        assert!(compare("0.41.1", "nightly").is_err());
        assert!(compare("0.41.1", "1.0.0-rc1").is_err());
    }
}
