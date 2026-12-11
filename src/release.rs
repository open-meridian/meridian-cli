//! Released binaries, and this one replaced by another (spec/the-cli, ruling
//! 8): `meridian --version`, `upgrade` and `uninstall`, and the same
//! download-and-check the install script does.
//!
//! Releases are GitHub's, one binary per target with its `.sha256` beside it
//! (ruling 2), and its third-party notices, `.THIRD_PARTY_NOTICES` (S10),
//! which are kept beside the binary as the install script keeps them. The
//! latest is found by following `/releases/latest`, which
//! GitHub answers with a redirect to its tag -- a page, not the API, so no
//! rate limit a firm's shared address could run out of. Nothing here is
//! asked unless a person asks for it: the CLI never looks for a newer
//! release on its own.
//!
//! The checksum catches a broken download, not a compromised release: it is
//! published beside the binary it describes. Signing is the gap ruling 8
//! names.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest as _, Sha256};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CORE_REV: &str = env!("MERIDIAN_CORE_REV");
pub const TARGET: &str = env!("MERIDIAN_TARGET");

const RELEASES: &str = "https://github.com/open-meridian/meridian-cli/releases";

/// What `meridian --version` says.
pub fn version_line() -> String {
    let core: String = CORE_REV.chars().take(12).collect();
    format!("meridian {VERSION} ({TARGET}; meridian-core {core})")
}

/// Where releases are: GitHub's, or `MERIDIAN_RELEASES` -- a mirror, or a
/// stand-in in a test -- which must be HTTPS unless it is this machine.
pub fn releases() -> Result<String, String> {
    releases_from(std::env::var("MERIDIAN_RELEASES").ok().as_deref())
}

fn releases_from(given: Option<&str>) -> Result<String, String> {
    let Some(given) = given.filter(|held| !held.is_empty()) else {
        return Ok(RELEASES.into());
    };
    let base = given.trim_end_matches('/').to_string();
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|at| {
            base == *at
                || base.starts_with(&format!("{at}:"))
                || base.starts_with(&format!("{at}/"))
        });
    if base.starts_with("https://") || local {
        Ok(base)
    } else {
        Err(format!(
            "MERIDIAN_RELEASES is {given}: releases come over https://, or plain http from this machine alone"
        ))
    }
}

/// The release binary for a target. Linux's are built static against musl,
/// so a glibc build is replaced by the musl binary for its architecture.
pub fn asset(target: &str) -> Option<String> {
    let arch = target.split('-').next()?;
    let named = if target.contains("-linux-") {
        format!("{arch}-unknown-linux-musl")
    } else {
        target.to_string()
    };
    [
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
    ]
    .contains(&named.as_str())
    .then(|| format!("meridian-{named}"))
}

/// The tag a `/releases/latest` redirect names: `.../releases/tag/v0.2.0`.
pub fn tag_of(location: &str) -> Option<String> {
    let tag = location.split("/releases/tag/").nth(1)?;
    let tag = tag.split(['?', '#', '/']).next()?;
    (!tag.is_empty()).then(|| tag.to_string())
}

/// `v0.2.0` or `0.2.0` as a version to compare: numbers, dot by dot.
fn numbers(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .map_while(|part| part.parse().ok())
        .collect()
}

pub fn compare(a: &str, b: &str) -> Ordering {
    numbers(a).cmp(&numbers(b))
}

/// Whether `bytes` are what a `.sha256` file says: its first field, which is
/// all there is to compare whatever file name `shasum` wrote after it.
pub fn checksum_matches(bytes: &[u8], sha256_file: &str) -> bool {
    let expected = sha256_file.split_whitespace().next().unwrap_or_default();
    expected.len() == 64 && expected.eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(bytes)))
}

/// The binary running, with any link to it followed: what is replaced.
pub fn this_binary() -> Result<PathBuf, String> {
    let exe =
        std::env::current_exe().map_err(|failed| format!("where this binary is: {failed}"))?;
    std::fs::canonicalize(&exe).map_err(|failed| format!("{}: {failed}", exe.display()))
}

/// Whether a file can be written into `dir`, found out by writing one: a
/// root-owned directory, or one a package manager keeps, says no before
/// anything else is done.
pub fn writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".meridian-probe-{}", std::process::id()));
    std::fs::write(&probe, b"").map_err(|failed| {
        format!(
            "{} cannot be written ({failed}), and this binary lives there; \
             run this as whoever owns it, or reinstall with the install script",
            dir.display()
        )
    })?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

/// Put `bytes` where `exe` is, whole or not at all: written beside it and
/// renamed over it, so an interrupted upgrade leaves the old binary. It is
/// run there first (`--version`), so a release that does not run on this
/// system -- one built for a newer macOS than this one, outside the
/// supported window (ruling 1033) -- leaves the old binary too.
pub fn replace(exe: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = exe.parent().ok_or("this binary is in no directory")?;
    let beside = dir.join(format!(".meridian-upgrade-{}", std::process::id()));
    let written = (|| {
        std::fs::write(&beside, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&beside, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok::<(), std::io::Error>(())
    })();
    if let Err(failed) = written {
        let _ = std::fs::remove_file(&beside);
        return Err(format!("{} was left as it was: {failed}", exe.display()));
    }
    if let Err(why) = runs(&beside) {
        let _ = std::fs::remove_file(&beside);
        return Err(format!(
            "the release does not run on this system ({why}); {} was left as it was. \
             The systems it runs on: {SUPPORTED}",
            exe.display()
        ));
    }
    if let Err(failed) = std::fs::rename(&beside, exe) {
        let _ = std::fs::remove_file(&beside);
        return Err(format!("{} was left as it was: {failed}", exe.display()));
    }
    Ok(())
}

/// The third-party notices a release publishes beside each binary
/// (release.yaml), by the suffix after the binary's name.
pub const NOTICES: &str = "THIRD_PARTY_NOTICES";

/// Where a binary's notices are kept: beside it, `meridian.THIRD_PARTY_NOTICES`
/// beside `meridian`, as the install script puts them.
pub fn notices_of(exe: &Path) -> PathBuf {
    let name = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "meridian".into());
    exe.with_file_name(format!("{name}.{NOTICES}"))
}

/// A release's binary for this machine, and its notices: none from a release
/// published before they were.
pub struct Release {
    pub binary: Vec<u8>,
    pub notices: Option<Vec<u8>>,
}

/// The release put where `exe` is (`replace`), then its notices beside it,
/// written beside them and renamed over them; a release with none leaves
/// none from another.
pub fn install(exe: &Path, release: &Release) -> Result<(), String> {
    replace(exe, &release.binary)?;
    let notices = notices_of(exe);
    let placed = match &release.notices {
        Some(text) => {
            let beside = exe.with_file_name(format!(".meridian-notices-{}", std::process::id()));
            let written =
                std::fs::write(&beside, text).and_then(|()| std::fs::rename(&beside, &notices));
            if written.is_err() {
                let _ = std::fs::remove_file(&beside);
            }
            written
        }
        None => match std::fs::remove_file(&notices) {
            Err(failed) if failed.kind() != std::io::ErrorKind::NotFound => Err(failed),
            _ => Ok(()),
        },
    };
    placed.map_err(|failed| {
        format!(
            "{} was replaced, but its third-party notices, {}, were not: {failed}",
            exe.display(),
            notices.display()
        )
    })
}

/// What `uninstall` removes of this binary, a line each: its notices, where
/// they are beside it, and the binary.
pub fn listed(exe: &Path) -> String {
    let notices = notices_of(exe);
    if notices.exists() {
        format!("  {}\n  {}", notices.display(), exe.display())
    } else {
        format!("  {}", exe.display())
    }
}

/// The binary removed, and its notices beside it first.
pub fn remove(exe: &Path) -> Result<(), String> {
    for path in [notices_of(exe), exe.to_path_buf()] {
        match std::fs::remove_file(&path) {
            Err(failed) if path == exe || failed.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {failed}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Where the supported systems are said (README, "Supported systems").
pub const SUPPORTED: &str = "https://github.com/open-meridian/meridian-cli#supported-systems";

/// Whether the binary at `path` runs here: `--version`, answered with
/// success. Why not, where it does not: the first line it or the system said.
fn runs(path: &Path) -> Result<(), String> {
    // Just written: a process forked elsewhere in this one at that moment
    // may hold it open for writing until it execs, and the system then
    // refuses to run it (ETXTBSY) for that instant.
    let mut tries = 0;
    let output = loop {
        match std::process::Command::new(path).arg("--version").output() {
            Err(failed)
                if failed.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            done => break done.map_err(|failed| failed.to_string())?,
        }
    };
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(said
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("--version exited with {}", output.status)))
}

/// The header every request to a deployment names this CLI's version in
/// (W6.13): the deployment refuses one it cannot serve.
pub const VERSION_HEADER: &str = "meridian-cli-version";

/// Default headers for a client that talks to deployments.
pub fn naming_this_version() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        VERSION_HEADER,
        reqwest::header::HeaderValue::from_static(VERSION),
    );
    headers
}

/// A deployment's refusal of this CLI's version, as the person reads it: its
/// reason, and what to do about it. None for any other answer.
pub fn version_refused(status: reqwest::StatusCode, body: &str) -> Option<String> {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return None;
    }
    let said: serde_json::Value = serde_json::from_str(body).ok()?;
    (said["error"] == "cli_version").then(|| {
        format!(
            "{} (this is meridian {VERSION}; `meridian upgrade --to <version>` moves it)",
            said["reason"]
                .as_str()
                .unwrap_or("this deployment does not serve this CLI's version")
        )
    })
}

fn client(redirects: bool) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .redirect(if redirects {
            reqwest::redirect::Policy::limited(5)
        } else {
            reqwest::redirect::Policy::none()
        })
        .user_agent(format!("meridian/{VERSION}"))
        .build()
        .map_err(|failed| failed.to_string())
}

/// The latest release's tag.
pub async fn latest(base: &str) -> Result<String, String> {
    let answer = client(false)?
        .get(format!("{base}/latest"))
        .send()
        .await
        .map_err(|failed| format!("could not reach {base}: {failed}"))?;
    answer
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .and_then(tag_of)
        .ok_or_else(|| format!("{base} has no release published yet"))
}

/// A release's binary for this machine, checked against its checksum, and
/// its notices where the release published them.
pub async fn download(base: &str, tag: &str) -> Result<Release, String> {
    let name = asset(TARGET).ok_or(format!("no release is built for {TARGET}"))?;
    let http = client(true)?;
    let fetch = |url: String| {
        let http = http.clone();
        async move {
            let answer = http
                .get(&url)
                .send()
                .await
                .map_err(|failed| format!("could not reach {url}: {failed}"))?;
            if !answer.status().is_success() {
                return Err(format!("{url}: {}", answer.status()));
            }
            answer
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(|failed| format!("{url}: {failed}"))
        }
    };
    let binary = fetch(format!("{base}/download/{tag}/{name}")).await?;
    let sum = fetch(format!("{base}/download/{tag}/{name}.sha256")).await?;
    if !checksum_matches(&binary, &String::from_utf8_lossy(&sum)) {
        return Err(format!(
            "{name} from {tag} is not what its checksum says; nothing was changed"
        ));
    }
    let url = format!("{base}/download/{tag}/{name}.{NOTICES}");
    let answer = http
        .get(&url)
        .send()
        .await
        .map_err(|failed| format!("could not reach {url}: {failed}"))?;
    let notices = match answer.status() {
        reqwest::StatusCode::NOT_FOUND => None,
        status if !status.is_success() => {
            return Err(format!("{url}: {status}; nothing was changed"))
        }
        _ => Some(
            answer
                .bytes()
                .await
                .map_err(|failed| format!("{url}: {failed}"))?
                .to_vec(),
        ),
    };
    Ok(Release { binary, notices })
}

#[cfg(test)]
mod tests;
