use std::fmt;
use std::time::Duration;

use serde::Deserialize;

pub const DEFAULT_URL: &str = "https://api.github.com/repos/YQXYK/AcctVault/releases/latest";
pub const FALLBACK_URL: &str = "https://github.com/YQXYK/AcctVault/releases.atom";
const USER_AGENT: &str = "AcctVault-UpdateCheck/1.0";

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("网络错误：{0}")]
    Network(String),
    #[error("GitHub 返回 HTTP {0}（403 通常是匿名请求限流）")]
    Http(u16),
    #[error("无法解析 Releases 响应")]
    Parse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').or_else(|| text.strip_prefix('V')).unwrap_or(text);
        let core = text
            .split(['-', '+'])
            .next()
            .unwrap_or(text);
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("package version is semver")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    pub html_url: String,
    pub published_at: String,
    pub zip_name: Option<String>,
}

#[derive(Deserialize)]
struct ReleaseJson {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    #[serde(default)]
    name: String,
}

fn build_agent(proxy: &str) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20));
    if !proxy.trim().is_empty() {
        if let Ok(parsed) = ureq::Proxy::new(proxy.trim()) {
            builder = builder.proxy(parsed);
        }
    }
    builder.build()
}

/// Returns the newest release only when it is newer than the running build.
/// Queries the GitHub API first; on rate limiting or other failures it falls
/// back to the public releases feed, which is not subject to the same quota.
pub fn check(proxy: &str) -> Result<Option<Release>, UpdateError> {
    match check_api(proxy, DEFAULT_URL) {
        Ok(release) => Ok(release),
        Err(error) => {
            log::warn!("release API unavailable ({error}), trying releases feed");
            match check_atom(proxy, FALLBACK_URL) {
                Ok(release) => Ok(release),
                Err(feed_error) if !proxy.trim().is_empty() => {
                    log::warn!("releases feed failed via proxy ({feed_error}), retrying direct");
                    check_atom("", FALLBACK_URL)
                }
                Err(feed_error) => Err(feed_error),
            }
        }
    }
}

/// Each feed entry holds a tag and its release page; assets are not included,
/// so the UI links to the release page instead of naming the zip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRelease {
    pub version: Version,
    pub tag: String,
    pub html_url: String,
}

fn check_api(proxy: &str, url: &str) -> Result<Option<Release>, UpdateError> {
    let response = build_agent(proxy)
        .request("GET", url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .call();
    match response {
        Ok(response) => {
            let body = response.into_string().map_err(|_| UpdateError::Parse)?;
            evaluate(&body)
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(code, _)) => Err(UpdateError::Http(code)),
        Err(ureq::Error::Transport(error)) => Err(UpdateError::Network(error.to_string())),
    }
}

fn check_atom(proxy: &str, url: &str) -> Result<Option<Release>, UpdateError> {
    let response = build_agent(proxy)
        .request("GET", url)
        .set("User-Agent", USER_AGENT)
        .call();
    match response {
        Ok(response) => {
            let body = response.into_string().map_err(|_| UpdateError::Parse)?;
            let entries = parse_atom(&body);
            Ok(entries
                .into_iter()
                .filter(|entry| entry.version > current_version())
                .max_by_key(|entry| entry.version)
                .map(|entry| Release {
                    version: entry.version,
                    tag: entry.tag,
                    html_url: entry.html_url,
                    published_at: String::new(),
                    zip_name: None,
                }))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(ureq::Error::Status(code, _)) => Err(UpdateError::Http(code)),
        Err(ureq::Error::Transport(error)) => Err(UpdateError::Network(error.to_string())),
    }
}

fn parse_atom(xml: &str) -> Vec<FeedRelease> {
    let mut out = Vec::new();
    for block in xml.split("<entry>").skip(1) {
        let block = block.split("</entry>").next().unwrap_or(block);
        let href = attr_of(block, "rel=\"alternate\"", "href=\"");
        let tag = href
            .as_deref()
            .and_then(|href| href.rsplit("/tag/").next())
            .map(str::to_string);
        let Some(tag) = tag else {
            continue;
        };
        let Some(version) = Version::parse(&tag) else {
            continue;
        };
        out.push(FeedRelease {
            version,
            tag,
            html_url: href.unwrap_or_default(),
        });
    }
    out
}

fn attr_of(text: &str, marker: &str, attr: &str) -> Option<String> {
    let rest = text.split(marker).nth(1)?;
    let rest = rest.split(attr).nth(1)?;
    let rest = rest.split('"').next()?;
    Some(rest.to_string())
}

fn evaluate(body: &str) -> Result<Option<Release>, UpdateError> {
    let json: ReleaseJson = serde_json::from_str(body).map_err(|_| UpdateError::Parse)?;
    Ok(newer_than_current(&json))
}

fn newer_than_current(json: &ReleaseJson) -> Option<Release> {
    if json.draft || json.prerelease {
        return None;
    }
    let version = Version::parse(&json.tag_name)?;
    if version <= current_version() {
        return None;
    }
    let zip_name = json
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .find(|name| name.ends_with("-win64.zip"))
        .map(str::to_string);
    Some(Release {
        version,
        tag: json.tag_name.clone(),
        html_url: json.html_url.clone(),
        published_at: json.published_at.clone(),
        zip_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn release_json(tag: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://example.invalid/r","published_at":"2026-12-08T00:00:00Z","draft":false,"prerelease":false,"assets":[{{"name":"AcctVault-9.9.9-win64.zip"}}]}}"#
        )
    }

    #[test]
    fn parses_versions() {
        assert_eq!(
            Version::parse("v0.2.1"),
            Some(Version { major: 0, minor: 2, patch: 1 })
        );
        assert_eq!(
            Version::parse("1.4"),
            Some(Version { major: 1, minor: 4, patch: 0 })
        );
        assert_eq!(
            Version::parse("2.0.0-beta.1"),
            Some(Version { major: 2, minor: 0, patch: 0 })
        );
        assert!(Version::parse("not-a-version").is_none());
    }

    #[test]
    fn compares_numerically() {
        let current = current_version();
        let newer = Version {
            major: current.major + 1,
            minor: 0,
            patch: 0,
        };
        assert!(newer > current);
    }

    #[test]
    fn only_reports_newer_releases() {
        let current = current_version();
        let newer = format!("v{}.{}.{}", current.major + 1, 0, 0);
        let parsed = evaluate(&release_json(&newer)).unwrap().unwrap();
        assert_eq!(parsed.version, Version { major: current.major + 1, minor: 0, patch: 0 });
        assert_eq!(parsed.zip_name.as_deref(), Some("AcctVault-9.9.9-win64.zip"));

        let same = format!("v{current}");
        assert!(evaluate(&release_json(&same)).unwrap().is_none());
    }

    #[test]
    fn skips_draft_and_prerelease() {
        let body = r#"{"tag_name":"v99.0.0","draft":true,"prerelease":false,"assets":[]}"#;
        assert!(evaluate(body).unwrap().is_none());
        let body = r#"{"tag_name":"v99.0.0","draft":false,"prerelease":true,"assets":[]}"#;
        assert!(evaluate(body).unwrap().is_none());
    }

    #[test]
    fn rejects_malformed_payloads() {
        assert!(matches!(evaluate("<html>"), Err(UpdateError::Parse)));
        assert!(evaluate(&release_json("nightly")).unwrap().is_none());
    }

    #[test]
    fn fetches_over_http() {
        let body = release_json("v99.0.0");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        });

        let found = check_api("", &format!("http://{addr}/latest")).unwrap().unwrap();
        assert_eq!(found.version, Version { major: 99, minor: 0, patch: 0 });
        handle.join().unwrap();
    }

    #[test]
    fn reports_missing_release() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });

        assert!(check_api("", &format!("http://{addr}/latest"))
            .unwrap()
            .is_none());
        handle.join().unwrap();
    }

    const ATOM: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from AcctVault</title>
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.1.0</id>
    <link rel="alternate" type="text/html" href="https://github.com/YQXYK/AcctVault/releases/tag/v0.1.0"/>
    <title>AcctVault 0.1.0</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1/v3.4.5</id>
    <link rel="alternate" type="text/html" href="https://github.com/YQXYK/AcctVault/releases/tag/v3.4.5"/>
    <title>AcctVault 3.4.5</title>
  </entry>
</feed>"#;

    #[test]
    fn parses_release_feed() {
        let entries = parse_atom(ATOM);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].version, Version { major: 3, minor: 4, patch: 5 });
        assert_eq!(
            entries[1].html_url,
            "https://github.com/YQXYK/AcctVault/releases/tag/v3.4.5"
        );
    }

    #[test]
    fn feed_fetch_selects_newest() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/atom+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                ATOM.len(),
                ATOM
            );
            let _ = stream.write_all(response.as_bytes());
        });

        let found = check_atom("", &format!("http://{addr}/releases.atom"))
            .unwrap()
            .unwrap();
        assert_eq!(found.version, Version { major: 3, minor: 4, patch: 5 });
        assert_eq!(found.tag, "v3.4.5");
        handle.join().unwrap();
    }

    #[test]
    fn feed_ignores_older_entries() {
        let url = "https://x/tag/v0.0.1";
        let xml = format!(
            r#"<feed><entry><link rel="alternate" href="{url}"/></entry></feed>"#
        );
        assert!(parse_atom(&xml).iter().all(|e| e.version <= current_version()));
    }

    /// Hits the real GitHub endpoints. Ignored by default; run with
    /// `cargo test --lib update::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_check() {
        let proxy = std::env::var("ACCTVAULT_TEST_PROXY").unwrap_or_default();
        let result = check(&proxy);
        println!("live update check ({proxy:?}): {result:?}");
        assert!(result.is_ok());
    }
}
