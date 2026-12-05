//! `bbr update` — self-update and version-notification subsystem.
//!
//! Checks GitHub releases for a newer version, downloads and installs
//! the binary, and provides a lightweight background check for the
//! default `bbr` / `bbr status` command path.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::cli::GlobalArgs;
use crate::commands::make_formatter;
use crate::error::{BitbucketError, Result};
use crate::output::theme::Theme;

// ---------------------------------------------------------------------------
// GitHub API types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[allow(dead_code)]
    body: Option<String>,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

// ---------------------------------------------------------------------------
// Output model
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Serialize)]
pub struct UpdateOut {
    pub current_version: String,
    pub latest_version: String,
    pub up_to_date: bool,
    pub release_url: Option<String>,
    pub install_hint: Option<String>,
    /// `true` when this run replaced the installed binary.
    pub installed: bool,
    /// Where the new binary was written (only after an install).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_path: Option<String>,
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, serde::Serialize)]
struct UpdateCache {
    last_check_epoch: u64,
    latest_version: String,
    release_url: String,
    /// The last check failed; retry after [`FAILED_CHECK_TTL_SECS`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    failed: bool,
}

const CACHE_TTL_SECS: u64 = 86400; // 24 hours

/// Back-off after a failed check (offline, proxy, GitHub outage), so an
/// unreachable GitHub costs one attempt per hour rather than one per command.
const FAILED_CHECK_TTL_SECS: u64 = 3600;

fn cache_path() -> Option<PathBuf> {
    let dir = crate::config::config_dir()?;
    Some(dir.join("update-check.json"))
}

fn read_cache() -> Option<UpdateCache> {
    let path = cache_path()?;
    let data = fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

fn write_cache(cache: &UpdateCache) {
    if let Some(path) = cache_path() {
        if let Ok(data) = serde_json::to_string(cache) {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::write(path, data);
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cache_is_fresh() -> bool {
    read_cache()
        .map(|c| cache_entry_is_fresh(&c, now_epoch()))
        .unwrap_or(false)
}

fn cache_entry_is_fresh(cache: &UpdateCache, now: u64) -> bool {
    let ttl = if cache.failed {
        FAILED_CHECK_TTL_SECS
    } else {
        CACHE_TTL_SECS
    };
    now.saturating_sub(cache.last_check_epoch) < ttl
}

// ---------------------------------------------------------------------------
// Version comparison
// ---------------------------------------------------------------------------

/// Parse a release tag into its numeric components.
///
/// Tags come from the network, so only `^v?\d+(\.\d+)*([-+][0-9A-Za-z.+-]+)?$`
/// is accepted: anything else (control characters, escape sequences, stray
/// text) is rejected rather than compared or ever printed. A prerelease or
/// build suffix is validated and then dropped ("1.2.3-beta.1" -> "1.2.3") so
/// the numeric comparison works and a prerelease never compares higher than
/// the release it precedes.
fn parse_version(tag: &str) -> Option<Vec<u64>> {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    let (core, suffix) = match s.find(['-', '+']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    if let Some(suffix) = suffix {
        let valid = !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'));
        if !valid {
            return None;
        }
    }
    core.split('.')
        .map(|p| {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse::<u64>().ok()
        })
        .collect::<Option<Vec<_>>>()
}

/// A remote string made safe to print: control characters (including ESC)
/// become `?` and the length is capped.
fn printable(s: &str) -> String {
    s.chars()
        .take(64)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(mut a), Some(mut b)) => {
            // `1.2` and `1.2.0` are the same release: compare padded vectors
            // so a missing trailing component never reads as "older".
            let len = a.len().max(b.len());
            a.resize(len, 0);
            b.resize(len, 0);
            a > b
        }
        // Unparseable tags are never offered as upgrades: a stray or
        // malformed "latest" tag must not nag on every run.
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Target triple detection
// ---------------------------------------------------------------------------

/// Release targets this platform can run, most-preferred first.
///
/// Must stay in sync with the `release.yml` build matrix (and with
/// `install.sh`). Linux prefers the fully-static musl build, which has no
/// glibc version floor and therefore runs on Alpine and every glibc distro;
/// the gnu build is the fallback for older releases that predate musl
/// artifacts.
fn target_candidates() -> Vec<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => vec!["x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"],
        ("aarch64", "linux") => vec!["aarch64-unknown-linux-musl", "aarch64-unknown-linux-gnu"],
        ("x86_64", "macos") => vec!["x86_64-apple-darwin"],
        ("aarch64", "macos") => vec!["aarch64-apple-darwin"],
        ("x86_64", "windows") => vec!["x86_64-pc-windows-msvc"],
        ("aarch64", "windows") => vec!["aarch64-pc-windows-msvc"],
        _ => Vec::new(),
    }
}

/// Release asset filenames this platform can install, most-preferred first.
///
/// `release.yml` packages Unix targets as `.tar.gz` and Windows as `.zip` —
/// the names must match what the pipeline actually publishes.
fn asset_candidates() -> Vec<String> {
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    target_candidates()
        .into_iter()
        .map(|t| format!("bbr-{t}.{ext}"))
        .collect()
}

/// Name of the binary inside the release archive / on disk.
fn binary_file_name() -> &'static str {
    if cfg!(windows) {
        "bbr.exe"
    } else {
        "bbr"
    }
}

// ---------------------------------------------------------------------------
// Install path detection
// ---------------------------------------------------------------------------

fn install_dir() -> Option<PathBuf> {
    // If the binary we're running was installed to a specific location, upgrade
    // it in place — this covers `cargo install` (which drops the binary in
    // ~/.cargo/bin) and other non-standard install paths. Falls back to the
    // conventional ~/.local/bin when the real path is unknowable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.is_dir() && !exe.is_symlink() {
                return Some(parent.to_path_buf());
            }
        }
    }
    // `dirs::home_dir()` resolves the home directory portably — `$HOME` is
    // not set on Windows (it uses `USERPROFILE`), so reading the env var
    // directly would make every fallback below unreachable there.
    if let Some(home) = dirs::home_dir() {
        let candidates = [home.join(".local").join("bin"), home.join("bin")];
        for d in &candidates {
            if d.is_dir() {
                return Some(d.clone());
            }
        }
        // Create ~/.local/bin if it doesn't exist
        let local_bin = home.join(".local").join("bin");
        if fs::create_dir_all(&local_bin).is_ok() {
            return Some(local_bin);
        }
    }
    if Path::new("/usr/local/bin").is_dir() {
        return Some(PathBuf::from("/usr/local/bin"));
    }
    None
}

// ---------------------------------------------------------------------------
// GitHub API helpers
// ---------------------------------------------------------------------------

const GITHUB_API: &str = "https://api.github.com/repos/themankindproject/bbr/releases/latest";

/// Hard ceiling on a self-update download (256 MiB). The release archive is
/// a few MB; the cap exists so a hostile or broken server cannot make us
/// allocate an arbitrary amount of memory from a forged `Content-Length`.
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const USER_AGENT: &str = concat!("bbr-update/", env!("CARGO_PKG_VERSION"));

/// Shared HTTP client for update checks (reused across calls).
fn update_client() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(10))
            .build()
            .ok()
    });
    CLIENT.get().and_then(|c| c.as_ref()).ok_or_else(|| {
        BitbucketError::Other(
            "failed to build HTTP client for update check (TLS backend missing?)".into(),
        )
    })
}

async fn fetch_latest_release() -> Result<GithubRelease> {
    let client = update_client()?;
    let resp = client
        .get(GITHUB_API)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(BitbucketError::Http)?;

    if !resp.status().is_success() {
        // The status is enough to report; never buffer an arbitrary error body.
        return Err(BitbucketError::Other(format!(
            "GitHub API returned {}",
            resp.status()
        )));
    }

    let mut release: GithubRelease = resp.json().await.map_err(BitbucketError::Http)?;
    // The tag is printed (stderr notice, JSON, release URL) and compared;
    // refuse anything that is not a plain version before it goes anywhere.
    release.tag_name = release.tag_name.trim().to_string();
    if parse_version(&release.tag_name).is_none() {
        return Err(BitbucketError::Other(format!(
            "GitHub returned an unrecognized release tag '{}'",
            printable(&release.tag_name)
        )));
    }
    Ok(release)
}

// ---------------------------------------------------------------------------
// Background update check (printed to stderr, never fatal)
// ---------------------------------------------------------------------------

pub async fn notify_if_outdated() {
    // Skip in CI / automation environments
    if std::env::var("CI").is_ok()
        || std::env::var("GITHUB_ACTIONS").is_ok()
        || std::env::var("GITLAB_CI").is_ok()
        || std::env::var("TF_BUILD").is_ok()
        || std::env::var("BATCH").is_ok()
    {
        return;
    }

    // Only check once per cache TTL
    if cache_is_fresh() {
        return;
    }

    // Record the attempt *before* the request, as a failed check: plain `bbr`
    // stops waiting for this task after a short grace period, so a request to
    // an unreachable GitHub is usually abandoned before it can fail. Without
    // this marker every later command would start (and wait for) a new one.
    // Success below overwrites it; the last known version is kept meanwhile.
    let previous = read_cache();
    write_cache(&UpdateCache {
        last_check_epoch: now_epoch(),
        latest_version: previous
            .as_ref()
            .map(|c| c.latest_version.clone())
            .unwrap_or_default(),
        release_url: previous.map(|c| c.release_url).unwrap_or_default(),
        failed: true,
    });

    let release = match fetch_latest_release().await {
        Ok(r) => r,
        Err(_) => return,
    };

    let latest = release.tag_name.trim().to_string();
    let current = env!("CARGO_PKG_VERSION");

    write_cache(&UpdateCache {
        last_check_epoch: now_epoch(),
        latest_version: latest.clone(),
        release_url: format!("https://github.com/themankindproject/bbr/releases/tag/{latest}"),
        failed: false,
    });

    if !is_newer(&latest, current) {
        return;
    }

    let _ = writeln!(
        io::stderr(),
        "\n  A newer version of bbr is available: {} (current: {})",
        latest,
        current,
    );
    let _ = writeln!(
        io::stderr(),
        "  Run `bbr update` to upgrade automatically.\n"
    );
}

/// Compare the running version against the latest GitHub release tag.
/// Returns `Ok(Some(latest))` when an update is available, `Ok(None)` when
/// current, and `Err` when the check itself failed. Used by `bbr update`
/// and the `bbr doctor` version check.
pub(crate) async fn outdated_version() -> Result<Option<String>> {
    let release = fetch_latest_release().await?;
    let latest = release.tag_name.trim().to_string();
    let current = env!("CARGO_PKG_VERSION");
    if is_newer(&latest, current) {
        Ok(Some(latest))
    } else {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// `bbr update` command
// ---------------------------------------------------------------------------

/// Detect a copy of `bbr` that a package manager owns, and refuse to
/// overwrite it.
///
/// Self-update writes the new binary over `current_exe()`. When that path is
/// Homebrew's Cellar, Scoop's apps directory, or a distro package's
/// `/usr/bin`, replacing the file out from under the package manager leaves
/// the system in a state where `brew upgrade`/`apt upgrade` will silently
/// undo the change, or the package database and the file on disk disagree.
/// Users should upgrade through the same channel that installed them.
fn package_manager_owner(exe: &Path) -> Option<&'static str> {
    let path = exe.to_string_lossy();
    // Normalize separators so the Windows checks work on any host.
    let lower = path.replace('\\', "/").to_ascii_lowercase();

    if lower.contains("/cellar/") || lower.contains("/homebrew/") || lower.contains("/linuxbrew/") {
        return Some("Homebrew");
    }
    if lower.contains("/scoop/apps/") || lower.contains("\\scoop\\") {
        return Some("Scoop");
    }
    if lower.contains("/nix/store/") {
        return Some("Nix");
    }
    // System-wide Unix prefixes are owned by apt/dnf/pacman. `/usr/local/bin`
    // is deliberately absent: distro packages never install there, and
    // `install.sh` itself uses it when no user directory is writable. A
    // Homebrew link in it is caught by resolving symlinks (see
    // [`installed_package_owner`]).
    if ["/usr/bin/", "/bin/", "/snap/"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return Some("your system package manager");
    }
    None
}

/// [`package_manager_owner`] for the executable as launched and as resolved
/// through symlinks: on Intel macOS Homebrew exposes `/usr/local/bin/bbr` as a
/// link into `/usr/local/Cellar/...`.
fn installed_package_owner(exe: &Path) -> Option<&'static str> {
    package_manager_owner(exe).or_else(|| {
        fs::canonicalize(exe)
            .ok()
            .and_then(|real| package_manager_owner(&real))
    })
}

/// The command a user should run instead of `bbr update`, per channel.
fn package_manager_hint(owner: &str) -> &'static str {
    match owner {
        "Homebrew" => "brew upgrade bbr",
        "Scoop" => "scoop update bbr",
        "Nix" => "nix profile upgrade bbr",
        _ => "your package manager's upgrade command",
    }
}

pub async fn run(g: &GlobalArgs, check_only: bool) -> Result<()> {
    // Fail fast on a package-managed install, before any network work.
    if !check_only {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(owner) = installed_package_owner(&exe) {
                return Err(BitbucketError::Usage(format!(
                    "this bbr was installed by {owner}, so it manages its own updates.\n                       Run `{}` instead.\n                       To force a self-update anyway, reinstall via:\n                         curl -fsSL https://github.com/themankindproject/bbr/raw/main/install.sh | bash",
                    package_manager_hint(owner)
                )));
            }
        }
    }

    let loading =
        crate::commands::SpinnerGuard::new(crate::commands::make_spinner(g.json, g.quiet));
    loading.set_message("Checking for updates...");

    let release = fetch_latest_release().await?;
    let current = env!("CARGO_PKG_VERSION");
    let latest = release.tag_name.trim().to_string();

    if !is_newer(&latest, current) {
        loading.finish();
        let out = UpdateOut {
            current_version: current.to_string(),
            latest_version: latest,
            up_to_date: true,
            release_url: None,
            install_hint: None,
            installed: false,
            install_path: None,
        };
        let human = render_update(&out);
        return make_formatter(g).print(&out, &human);
    }

    loading.finish();

    if check_only {
        let out = UpdateOut {
            current_version: current.to_string(),
            latest_version: latest,
            up_to_date: false,
            release_url: Some(format!(
                "https://github.com/themankindproject/bbr/releases/tag/{}",
                release.tag_name.trim()
            )),
            install_hint: Some("Run `bbr update` to install.".into()),
            installed: false,
            install_path: None,
        };
        let human = render_update(&out);
        return make_formatter(g).print(&out, &human);
    }

    let loading =
        crate::commands::SpinnerGuard::new(crate::commands::make_spinner(g.json, g.quiet));
    let arrow = if crate::output::theme::Theme::current().unicode_enabled() {
        "→"
    } else {
        "->"
    };
    loading.set_message(format!("Updating bbr {} {arrow} {}...", current, latest));

    // The download below runs its own progress bar on stderr; finish this
    // spinner first, or the two animations fight over the terminal and the
    // download progress flickers.
    loading.finish();

    let installed_to = download_and_install(&release, &latest, g.json, g.quiet).await?;

    write_cache(&UpdateCache {
        last_check_epoch: now_epoch(),
        latest_version: latest.clone(),
        release_url: String::new(),
        failed: false,
    });

    if g.json {
        let out = install_receipt(current, &latest, &installed_to);
        return make_formatter(g).print(&out, "");
    }
    if !g.quiet {
        let theme = Theme::current();
        eprintln!("{}  Updated bbr to {latest}", theme.checkmark());
    }

    Ok(())
}

/// The `--json` receipt printed after a successful install. `current` is the
/// version that was running; `latest` is what is now installed.
fn install_receipt(current: &str, latest: &str, installed_to: &Path) -> UpdateOut {
    UpdateOut {
        current_version: current.to_string(),
        latest_version: latest.to_string(),
        up_to_date: true,
        release_url: Some(format!(
            "https://github.com/themankindproject/bbr/releases/tag/{latest}"
        )),
        install_hint: None,
        installed: true,
        install_path: Some(installed_to.display().to_string()),
    }
}

fn render_update(out: &UpdateOut) -> String {
    let theme = Theme::current();
    let mut s = String::new();

    if out.up_to_date {
        let mark = if theme.unicode_enabled() { "✓" } else { "OK" };
        let _ = std::fmt::Write::write_fmt(
            &mut s,
            format_args!(
                "{}  bbr {} — up to date\n",
                theme.success(mark),
                out.current_version
            ),
        );
    } else {
        let _ = std::fmt::Write::write_fmt(
            &mut s,
            format_args!(
                "{}  New version available: {} (current: {})\n",
                theme.warn("!"),
                out.latest_version,
                out.current_version
            ),
        );
        if let Some(url) = &out.release_url {
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!("   Release: {url}\n"));
        }
        if let Some(hint) = &out.install_hint {
            let _ = std::fmt::Write::write_fmt(&mut s, format_args!("   {hint}\n"));
        }
    }

    s
}

// ---------------------------------------------------------------------------
// Download + extract helper
// ---------------------------------------------------------------------------

async fn download_and_install(
    release: &GithubRelease,
    _latest: &str,
    json: bool,
    quiet: bool,
) -> Result<PathBuf> {
    let candidates = asset_candidates();
    if candidates.is_empty() {
        return Err(BitbucketError::Other(format!(
            "Unsupported platform: {}-{}",
            std::env::consts::ARCH,
            std::env::consts::OS,
        )));
    }
    // Prefer musl on Linux but accept the gnu build when the release predates
    // musl artifacts, instead of failing on a missing asset.
    let asset = candidates
        .iter()
        .find_map(|name| release.assets.iter().find(|a| &a.name == name))
        .ok_or_else(|| {
            BitbucketError::Other(format!(
                "No release asset found for {} (looked for: {})",
                candidates[0],
                candidates.join(", ")
            ))
        })?;
    let target_name = asset.name.clone();

    let dest_dir = install_dir().ok_or_else(|| {
        BitbucketError::Other(
            "Cannot determine install directory. Try: \
             `curl -fsSL https://raw.githubusercontent.com/themankindproject/bbr/main/install.sh | sh`"
                .into(),
        )
    })?;
    let dest_path = dest_dir.join(binary_file_name());

    // Probe writability BEFORE downloading so a permission problem fails fast
    // with an actionable message instead of after a multi-MB download.
    if let Err(e) = tempfile::NamedTempFile::new_in(&dest_dir) {
        return Err(BitbucketError::Other(format!(
            "Install directory {} is not writable: {e}.\n\
             Re-run with elevated permissions (e.g. `sudo bbr update`) \
             or install bbr somewhere on your PATH that you own.",
            dest_dir.display()
        )));
    }

    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(BitbucketError::Http)?;

    let resp = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(BitbucketError::Http)?;

    if !resp.status().is_success() {
        return Err(BitbucketError::Other(format!(
            "Download failed: HTTP {}",
            resp.status()
        )));
    }

    // Stream the download with a progress bar — multi-MB binaries on slow
    // links otherwise look like a hang.
    let total_size = resp.content_length();
    // The declared length comes from the server, so it cannot be trusted for an
    // allocation: reject an absurd size up front, and clamp the pre-allocation
    // so a bogus `Content-Length` cannot abort the process before we ever get
    // to verify the checksum.
    if let Some(total) = total_size {
        if total > MAX_DOWNLOAD_BYTES {
            return Err(BitbucketError::Other(format!(
                "Refusing to download {total} bytes for {target_name}:                  over the {} MiB limit.",
                MAX_DOWNLOAD_BYTES / (1024 * 1024)
            )));
        }
    }
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> =
        Vec::with_capacity(total_size.unwrap_or(0).min(MAX_DOWNLOAD_BYTES) as usize);

    let pb = if json || quiet || std::env::var_os("BBR_QUIET").is_some() {
        indicatif::ProgressBar::hidden()
    } else if let Some(total) = total_size {
        let pb = indicatif::ProgressBar::new(total);
        pb.set_draw_target(indicatif::ProgressDrawTarget::stderr_with_hz(20));
        pb.set_style(
            indicatif::ProgressStyle::with_template(
                "{spinner:.cyan} Downloading {msg} {bytes}/{total_bytes} ({eta} left)",
            )
            .unwrap_or_else(|_| indicatif::ProgressStyle::default_bar()),
        );
        pb.set_message(target_name.clone());
        pb
    } else {
        let pb = indicatif::ProgressBar::new_spinner();
        pb.set_draw_target(indicatif::ProgressDrawTarget::stderr_with_hz(20));
        pb.enable_steady_tick(std::time::Duration::from_millis(80));
        pb.set_style(
            indicatif::ProgressStyle::with_template("{spinner:.cyan} Downloading {msg} {bytes}")
                .unwrap_or_else(|_| indicatif::ProgressStyle::default_spinner()),
        );
        pb.set_message(target_name.clone());
        pb
    };

    use futures::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(BitbucketError::Http)?;
        // Enforce the cap on the streamed bytes too, so a chunked response
        // with no declared length is still bounded.
        if buf.len() as u64 + chunk.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(BitbucketError::Other(format!(
                "Download of {target_name} exceeded the {} MiB limit.",
                MAX_DOWNLOAD_BYTES / (1024 * 1024)
            )));
        }
        buf.extend_from_slice(&chunk);
        pb.set_position(buf.len() as u64);
    }
    pb.finish_and_clear();

    let bytes = buf;

    // --- SHA256 integrity verification (fail-closed) ---
    // Look for a checksums asset (checksums.txt or SHA256SUMS) in the release.
    // The release pipeline always publishes checksums.txt, so a missing or
    // incomplete checksum file is treated as a hard failure unless the user
    // explicitly opts out with BBR_SKIP_CHECKSUM=1.
    let skip_checksum = env_flag_enabled("BBR_SKIP_CHECKSUM");
    let checksum_asset = release.assets.iter().find(|a| {
        let name = a.name.to_ascii_lowercase();
        name == "checksums.txt"
            || name == "sha256sums"
            || name == "sha256sums.txt"
            || name.contains("checksum")
    });

    let mut verified = false;
    if let Some(cs_asset) = checksum_asset {
        let cs_resp = client
            .get(&cs_asset.browser_download_url)
            .send()
            .await
            .map_err(BitbucketError::Http)?;
        if cs_resp.status().is_success() {
            let cs_text = cs_resp.text().await.map_err(BitbucketError::Http)?;
            if let Some(expected_hash) = parse_checksum_for_asset(&cs_text, &target_name) {
                let actual_hash = sha256_hex(&bytes);
                if actual_hash != expected_hash {
                    return Err(BitbucketError::Other(format!(
                        "SHA256 checksum mismatch for {target_name}!\n\
                         Expected: {expected_hash}\n\
                         Got:      {actual_hash}\n\
                         The downloaded archive may be corrupted or tampered with. \
                         Aborting update."
                    )));
                }
                verified = true;
                crate::log_debug!("SHA256 checksum verified for {target_name}");
            } else {
                crate::log_warn!("Checksum file found but no entry for {target_name}");
            }
        } else {
            crate::log_warn!(
                "Checksum asset returned HTTP {}; could not verify",
                cs_resp.status()
            );
        }
    }

    if !verified {
        if skip_checksum {
            let mark = if crate::output::theme::Theme::current().unicode_enabled() {
                "⚠"
            } else {
                "!"
            };
            eprintln!(
                "  {mark} Warning: BBR_SKIP_CHECKSUM=1 set — installing without \
                 integrity verification."
            );
        } else {
            return Err(BitbucketError::Other(format!(
                "Could not verify the integrity of {target_name}: no usable \
                 checksum entry in this release.\n\
                 Refusing to install an unverified binary. If you trust this \
                 source and accept the risk, re-run with BBR_SKIP_CHECKSUM=1."
            )));
        }
    }

    // Extract the binary from the archive (tar.gz on Unix, zip on Windows)
    // and install it atomically.
    let bin_name = binary_file_name();
    let extracted = if target_name.ends_with(".zip") {
        extract_from_zip(&bytes, &dest_dir, &dest_path, bin_name)?
    } else {
        extract_from_tar_gz(&bytes, &dest_dir, &dest_path, bin_name)?
    };

    if !extracted {
        return Err(BitbucketError::Other(format!(
            "Archive does not contain a '{bin_name}' binary (a regular, non-empty file)"
        )));
    }

    Ok(dest_path)
}

/// Extract `bin_name` from a gzipped tar archive into `dest_path`.
fn extract_from_tar_gz(
    bytes: &[u8],
    dest_dir: &Path,
    dest_path: &Path,
    bin_name: &str,
) -> Result<bool> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));

    for entry in archive
        .entries()
        .map_err(|e| BitbucketError::Other(format!("Failed to read archive: {e}")))?
    {
        let mut entry = entry
            .map_err(|e| BitbucketError::Other(format!("Failed to read archive entry: {e}")))?;

        let path = entry
            .path()
            .map_err(|e| BitbucketError::Other(format!("Invalid archive entry path: {e}")))?
            .into_owned();

        if path.file_name().and_then(|n| n.to_str()) == Some(bin_name) {
            // A directory, symlink or empty file named `bbr` must never replace
            // the installed binary: only a real, non-empty regular file counts.
            let header = entry.header();
            if !header.entry_type().is_file() || header.size().unwrap_or(0) == 0 {
                continue;
            }
            let mut tmp = tempfile::NamedTempFile::new_in(dest_dir).map_err(|e| {
                BitbucketError::Other(format!(
                    "Failed to create temp file in {}: {e}",
                    dest_dir.display()
                ))
            })?;
            std::io::copy(&mut entry, &mut tmp)
                .map_err(|e| BitbucketError::Other(format!("Failed to write temp file: {e}")))?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let tmp_path = tmp.path().to_path_buf();
                fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755)).map_err(|e| {
                    BitbucketError::Other(format!("Failed to set permissions: {e}"))
                })?;
            }

            install_binary(tmp, dest_path)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Extract `bin_name` from a zip archive into `dest_path` (Windows assets).
#[cfg(windows)]
fn extract_from_zip(
    bytes: &[u8],
    dest_dir: &Path,
    dest_path: &Path,
    bin_name: &str,
) -> Result<bool> {
    use std::io::Read;

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| BitbucketError::Other(format!("Failed to read zip archive: {e}")))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| BitbucketError::Other(format!("Failed to read zip entry: {e}")))?;
        if !entry.is_file() {
            continue;
        }
        // Match on the file name component only — release archives may nest
        // the binary under a directory. zip 9 returns the name as a Result.
        let entry_name = entry
            .name()
            .map_err(|e| BitbucketError::Other(format!("Failed to read zip entry name: {e}")))?;
        let name_matches = std::path::Path::new(entry_name.as_ref())
            .file_name()
            .and_then(|n| n.to_str())
            == Some(bin_name);
        if !name_matches {
            continue;
        }

        let mut buf = Vec::new();
        entry
            .read_to_end(&mut buf)
            .map_err(|e| BitbucketError::Other(format!("Failed to read zip entry: {e}")))?;
        // Same rule as the tar path: only a non-empty regular file is a binary.
        if buf.is_empty() {
            continue;
        }

        let mut tmp = tempfile::NamedTempFile::new_in(dest_dir).map_err(|e| {
            BitbucketError::Other(format!(
                "Failed to create temp file in {}: {e}",
                dest_dir.display()
            ))
        })?;
        tmp.write_all(&buf)
            .map_err(|e| BitbucketError::Other(format!("Failed to write temp file: {e}")))?;

        install_binary(tmp, dest_path)?;
        return Ok(true);
    }
    Ok(false)
}

/// Zip extraction is only compiled on Windows (the only platform that ships
/// .zip assets); other platforms never see a .zip target name.
#[cfg(not(windows))]
fn extract_from_zip(
    _bytes: &[u8],
    _dest_dir: &Path,
    _dest_path: &Path,
    _bin_name: &str,
) -> Result<bool> {
    Err(BitbucketError::Other(
        "zip assets are only supported on Windows builds".into(),
    ))
}

/// Move a fully-written temp file into place as the new binary.
///
/// On Windows the currently-running executable is locked against deletion or
/// overwrite, so the old binary is first renamed out of the way (renaming a
/// running .exe IS permitted). If the final move then fails (antivirus lock,
/// disk full, permissions), the old binary is restored so a failed update can
/// never leave the install with no `bbr.exe` at all.
fn install_binary(tmp: tempfile::NamedTempFile, dest_path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let mut old_path = dest_path.to_path_buf();
        let mut moved_aside = false;
        if dest_path.exists() {
            let mut old_name = dest_path
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_default();
            old_name.push(".old");
            old_path.set_file_name(old_name);
            let _ = fs::remove_file(&old_path);
            fs::rename(dest_path, &old_path).map_err(|e| {
                BitbucketError::Other(format!(
                    "Failed to move the running binary out of the way ({}): {e}. \
                     Close other bbr processes and retry.",
                    dest_path.display()
                ))
            })?;
            moved_aside = true;
        }

        if let Err(e) = tmp.persist(dest_path) {
            if moved_aside {
                // Put the working binary back: a failed update must not brick
                // the tool.
                if let Err(restore_err) = fs::rename(&old_path, dest_path) {
                    return Err(BitbucketError::Other(format!(
                        "Failed to install to {}: {}.\n\
                         Could not restore the previous binary from {} either ({}). \
                         Recover it manually by renaming that file to {}.",
                        dest_path.display(),
                        e.error,
                        old_path.display(),
                        restore_err,
                        dest_path.display(),
                    )));
                }
            }
            return Err(BitbucketError::Other(format!(
                "Failed to install to {}: {}. The previous binary was restored.",
                dest_path.display(),
                e.error
            )));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        tmp.persist(dest_path).map_err(|e| {
            BitbucketError::Other(format!(
                "Failed to install to {}: {}",
                dest_path.display(),
                e.error
            ))
        })?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// SHA256 helpers
// ---------------------------------------------------------------------------

/// Compute the hex-encoded SHA256 hash of some bytes.
fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    let hash = hasher.finalize();
    // Format as lowercase hex
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parse a checksums file (format: `<hex-hash>  <filename>` or `<hex-hash> *<filename>`)
/// and return the expected hash for the given asset name.
fn parse_checksum_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Common formats:
        //   abc123def  filename.tar.gz
        //   abc123def *filename.tar.gz
        let parts: Vec<&str> = line.splitn(2, |c: char| c.is_whitespace()).collect();
        if parts.len() == 2 {
            let hash = parts[0].trim();
            let name = parts[1].trim().trim_start_matches('*');
            // Match on the basename of the entry path. Comparing with
            // `ends_with` would let a sibling asset whose name merely ends
            // with ours (e.g. "old-bbr-x86_64.tar.gz") match by accident.
            let basename = std::path::Path::new(name)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(name);
            if basename == asset_name {
                // Validate it looks like a hex hash (64 chars for SHA256)
                if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Some(hash.to_lowercase());
                }
            }
        }
    }
    None
}

/// True when an env var is set to a truthy value (`1`, `true`, `yes`, `on`,
/// case-insensitive). Merely being present (or set to `0`/empty) is NOT
/// enough — `BBR_SKIP_CHECKSUM=0` must not skip verification.
fn env_flag_enabled(name: &str) -> bool {
    match std::env::var(name) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_package_manager_owned_paths() {
        // Homebrew (macOS + Linuxbrew)
        assert_eq!(
            package_manager_owner(Path::new("/opt/homebrew/Cellar/bbr/0.2.5/bin/bbr")),
            Some("Homebrew")
        );
        assert_eq!(
            package_manager_owner(Path::new("/home/linuxbrew/.linuxbrew/bin/bbr")),
            Some("Homebrew")
        );
        // Scoop
        assert_eq!(
            package_manager_owner(Path::new(r"C:\Users\me\scoop\apps\bbr\current\bbr.exe")),
            Some("Scoop")
        );
        // Nix
        assert_eq!(
            package_manager_owner(Path::new("/nix/store/abc123-bbr-0.2.5/bin/bbr")),
            Some("Nix")
        );
        // Distro packages
        assert_eq!(
            package_manager_owner(Path::new("/usr/bin/bbr")),
            Some("your system package manager")
        );
        // Intel-mac Homebrew links /usr/local/bin/bbr into the Cellar.
        assert_eq!(
            package_manager_owner(Path::new("/usr/local/Cellar/bbr/0.4.1/bin/bbr")),
            Some("Homebrew")
        );
    }

    #[test]
    fn allows_self_managed_install_paths() {
        // The install.sh destination and cargo-install destinations.
        assert_eq!(
            package_manager_owner(Path::new("/home/me/.local/bin/bbr")),
            None
        );
        assert_eq!(
            package_manager_owner(Path::new("/home/me/.cargo/bin/bbr")),
            None
        );
        assert_eq!(
            package_manager_owner(Path::new("/home/me/.local/share/bbr/bin/bbr")),
            None
        );
    }

    #[test]
    fn usr_local_bin_is_self_managed_unless_it_links_into_homebrew() {
        // install.sh falls back to /usr/local/bin, and install_dir() reuses it,
        // so a plain install there must stay updatable.
        assert_eq!(package_manager_owner(Path::new("/usr/local/bin/bbr")), None);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_into_a_homebrew_cellar_is_package_managed() {
        let dir = tempfile::tempdir().unwrap();
        let cellar_bin = dir.path().join("Cellar/bbr/0.4.1/bin");
        fs::create_dir_all(&cellar_bin).unwrap();
        fs::write(cellar_bin.join("bbr"), b"#!/bin/sh\n").unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(cellar_bin.join("bbr"), bin.join("bbr")).unwrap();
        // The launched path alone looks self-managed...
        assert_eq!(package_manager_owner(&bin.join("bbr")), None);
        // ...but resolving the link reveals the Cellar.
        assert_eq!(installed_package_owner(&bin.join("bbr")), Some("Homebrew"));
    }

    #[test]
    fn parse_version_strips_v_prefix() {
        assert_eq!(parse_version("v1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("1.2.3"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn parse_version_handles_two_parts() {
        assert_eq!(parse_version("v1.2"), Some(vec![1, 2]));
    }

    #[test]
    fn parse_version_returns_none_for_invalid() {
        assert_eq!(parse_version("abc"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("v1.x.3"), None);
    }

    #[test]
    fn is_newer_detects_higher_version() {
        assert!(is_newer("v1.1.0", "v1.0.0"));
        assert!(is_newer("v2.0.0", "v1.9.9"));
        assert!(is_newer("v0.2.0", "v0.1.1"));
    }

    #[test]
    fn is_newer_returns_false_for_same() {
        assert!(!is_newer("v1.0.0", "v1.0.0"));
    }

    #[test]
    fn is_newer_returns_false_for_older() {
        assert!(!is_newer("v1.0.0", "v1.1.0"));
    }

    #[test]
    fn is_newer_falls_back_to_string_compare() {
        assert!(is_newer("v1.0.1", "v1.0.0"));
        assert!(!is_newer("v1.0.0", "v1.0.1"));
    }

    #[test]
    fn is_newer_treats_missing_trailing_components_as_zero() {
        assert!(!is_newer("v1.2", "1.2.0"));
        assert!(!is_newer("v1.2.0", "1.2"));
        assert!(is_newer("v1.2.1", "1.2"));
        assert!(!is_newer("v1.2", "1.2.1"));
    }

    #[test]
    fn unparseable_tags_are_never_offered_as_upgrades() {
        assert!(!is_newer("nightly", "0.2.5"));
        assert!(!is_newer("", "0.2.5"));
    }

    #[test]
    fn failed_checks_back_off_for_an_hour_not_a_day() {
        let now = 1_000_000;
        let entry = |age: u64, failed: bool| UpdateCache {
            last_check_epoch: now - age,
            latest_version: String::new(),
            release_url: String::new(),
            failed,
        };
        assert!(cache_entry_is_fresh(&entry(60, true), now));
        assert!(!cache_entry_is_fresh(
            &entry(FAILED_CHECK_TTL_SECS + 1, true),
            now
        ));
        assert!(cache_entry_is_fresh(
            &entry(FAILED_CHECK_TTL_SECS + 1, false),
            now
        ));
        assert!(!cache_entry_is_fresh(
            &entry(CACHE_TTL_SECS + 1, false),
            now
        ));
        // Older cache files without the field still parse as successful checks.
        let legacy: UpdateCache = serde_json::from_str(
            r#"{"last_check_epoch":1,"latest_version":"v1","release_url":"u"}"#,
        )
        .unwrap();
        assert!(!legacy.failed);
    }

    #[test]
    fn render_update_shows_up_to_date() {
        let out = UpdateOut {
            current_version: "1.0.0".into(),
            latest_version: "1.0.0".into(),
            up_to_date: true,
            release_url: None,
            install_hint: None,
            installed: false,
            install_path: None,
        };
        let rendered = render_update(&out);
        assert!(rendered.contains("up to date"));
        assert!(rendered.contains("1.0.0"));
    }

    #[test]
    fn render_update_shows_new_version() {
        let out = UpdateOut {
            current_version: "1.0.0".into(),
            latest_version: "2.0.0".into(),
            up_to_date: false,
            release_url: Some("https://github.com/test/releases/tag/v2.0.0".into()),
            install_hint: Some("Run `bbr update`".into()),
            installed: false,
            install_path: None,
        };
        let rendered = render_update(&out);
        assert!(rendered.contains("2.0.0"));
        assert!(rendered.contains("1.0.0"));
    }

    #[test]
    fn sha256_hex_computes_known_hash() {
        // SHA256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
        let hash = sha256_hex(b"hello");
        assert_eq!(
            hash,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn parse_checksum_for_asset_standard_format() {
        let checksums = "\
abc123def456abc123def456abc123def456abc123def456abc123def456abcd  bbr-x86_64-unknown-linux-gnu.tar.gz\n\
def456abc123def456abc123def456abc123def456abc123def456abc123def4  bbr-aarch64-apple-darwin.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(
            result,
            Some("abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string())
        );
    }

    #[test]
    fn parse_checksum_for_asset_star_prefix() {
        let checksums =
            "abc123def456abc123def456abc123def456abc123def456abc123def456abcd *bbr-x86_64-unknown-linux-gnu.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(
            result,
            Some("abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string())
        );
    }

    #[test]
    fn parse_checksum_for_asset_not_found() {
        let checksums =
            "abc123def456abc123def456abc123def456abc123def456abc123def456abcd  other-file.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(result, None);
    }

    #[test]
    fn parse_checksum_for_asset_skips_comments_and_empty() {
        let checksums = "\
# SHA256 checksums\n\
\n\
abc123def456abc123def456abc123def456abc123def456abc123def456abcd  bbr-x86_64-unknown-linux-gnu.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(
            result,
            Some("abc123def456abc123def456abc123def456abc123def456abc123def456abcd".to_string())
        );
    }

    #[test]
    fn parse_checksum_for_asset_matches_basename_in_path() {
        // Checksum entries may carry a directory prefix; match on basename.
        let checksums =
            "abc123def456abc123def456abc123def456abc123def456abc123def456abcd  dist/bbr-x86_64-unknown-linux-gnu.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert!(result.is_some());
    }

    #[test]
    fn parse_checksum_for_asset_rejects_suffix_collision() {
        // A sibling asset whose name merely ENDS with ours must not match
        // (the old `ends_with` logic would have accepted this).
        let checksums =
            "abc123def456abc123def456abc123def456abc123def456abc123def456abcd  old-bbr-x86_64-unknown-linux-gnu.tar.gz\n";
        let result = parse_checksum_for_asset(checksums, "bbr-x86_64-unknown-linux-gnu.tar.gz");
        assert_eq!(result, None);
    }

    #[test]
    fn parse_version_rejects_tags_with_control_or_stray_characters() {
        for bad in [
            "v9.9.9-\x1b[2J",
            "v9.9.9-\x1b]52;c;AAAA\x07",
            "v9.9.9\n",
            "9.9.9-",
            "9.9.9-a b",
            "v9.9.9-rc\u{202e}1",
            "v+1",
            "v1..2",
            "v.1",
            "v1.2.",
            "v-1",
            "v1.+2",
            " v1.2.3",
        ] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
            assert!(!is_newer(bad, "0.1.0"), "{bad:?} must never be an upgrade");
        }
        for good in [
            "v1.2.3",
            "1.2",
            "7",
            "v1.2.3-rc.1",
            "1.2.3+build.5",
            "1.0.0-beta+exp.sha",
        ] {
            assert!(parse_version(good).is_some(), "{good:?}");
        }
    }

    #[test]
    fn printable_neutralizes_escape_sequences() {
        let shown = printable("v9.9.9-\x1b[2J\x07");
        assert!(!shown.chars().any(char::is_control), "{shown:?}");
        assert!(shown.starts_with("v9.9.9-"));
        assert_eq!(printable(&"x".repeat(500)).len(), 64);
    }

    #[test]
    fn parse_version_strips_prerelease_metadata() {
        // Prerelease/build metadata must not break numeric comparison.
        assert_eq!(parse_version("v1.2.3-beta.1"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("1.2.3+build.5"), Some(vec![1, 2, 3]));
    }

    #[test]
    fn is_newer_prerelease_not_newer_than_release() {
        // A prerelease of the same version must not be offered as an update.
        assert!(!is_newer("v1.2.3-beta.1", "v1.2.3"));
        // But a prerelease of a HIGHER version still is.
        assert!(is_newer("v1.3.0-rc.1", "v1.2.3"));
    }

    #[test]
    fn env_flag_enabled_requires_truthy_value() {
        let _guard = crate::test_support::env_lock();
        std::env::set_var("BBR_TEST_FLAG", "1");
        assert!(env_flag_enabled("BBR_TEST_FLAG"));
        std::env::set_var("BBR_TEST_FLAG", "true");
        assert!(env_flag_enabled("BBR_TEST_FLAG"));
        std::env::set_var("BBR_TEST_FLAG", "0");
        assert!(!env_flag_enabled("BBR_TEST_FLAG"));
        std::env::set_var("BBR_TEST_FLAG", "");
        assert!(!env_flag_enabled("BBR_TEST_FLAG"));
        std::env::remove_var("BBR_TEST_FLAG");
        assert!(!env_flag_enabled("BBR_TEST_FLAG"));
    }

    #[test]
    fn asset_name_matches_platform_archive_format() {
        // release.yml ships .zip for Windows and .tar.gz elsewhere; the
        // updater must look for exactly what the pipeline publishes.
        for name in asset_candidates() {
            if cfg!(windows) {
                assert!(
                    name.ends_with(".zip"),
                    "windows asset must be a zip: {name}"
                );
            } else {
                assert!(
                    name.ends_with(".tar.gz"),
                    "unix asset must be tar.gz: {name}"
                );
            }
        }
    }

    #[test]
    fn linux_prefers_musl_and_falls_back_to_gnu() {
        if cfg!(target_os = "linux") {
            let c = asset_candidates();
            assert!(
                c[0].contains("musl"),
                "linux should prefer the static musl build, got {c:?}"
            );
            assert!(
                c.iter().any(|n| n.contains("gnu")),
                "gnu must remain as a fallback for older releases: {c:?}"
            );
        }
    }

    #[test]
    fn unknown_platform_has_no_candidates() {
        // Sanity-check that the table is exhaustive for the platforms we
        // actually ship, so a new target cannot silently go missing.
        let c = asset_candidates();
        if matches!(std::env::consts::OS, "linux" | "macos" | "windows") {
            assert!(!c.is_empty(), "shipped OS must have at least one asset");
        }
    }

    #[test]
    fn binary_file_name_matches_platform() {
        if cfg!(windows) {
            assert_eq!(binary_file_name(), "bbr.exe");
        } else {
            assert_eq!(binary_file_name(), "bbr");
        }
    }

    #[test]
    fn install_receipt_reports_the_installed_binary() {
        let out = install_receipt("0.4.1", "v0.5.0", Path::new("/home/me/.local/bin/bbr"));
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["current_version"], "0.4.1");
        assert_eq!(json["latest_version"], "v0.5.0");
        assert_eq!(json["up_to_date"], true);
        assert_eq!(json["installed"], true);
        assert_eq!(json["install_path"], "/home/me/.local/bin/bbr");
        assert_eq!(
            json["release_url"],
            "https://github.com/themankindproject/bbr/releases/tag/v0.5.0"
        );
        // Check-only output never claims an install.
        let check = UpdateOut {
            current_version: "0.4.1".into(),
            latest_version: "v0.5.0".into(),
            up_to_date: false,
            release_url: None,
            install_hint: None,
            installed: false,
            install_path: None,
        };
        let json = serde_json::to_value(&check).unwrap();
        assert_eq!(json["installed"], false);
        assert!(json.get("install_path").is_none());
    }

    /// Build a gzipped tar from `(name, entry type, contents)` rows.
    fn tar_gz(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            if matches!(kind, tar::EntryType::Symlink) {
                header.set_link_name("/bin/sh").unwrap();
            }
            header.set_cksum();
            builder.append_data(&mut header, name, *data).unwrap();
        }
        let raw = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&raw).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn tar_extraction_requires_a_regular_non_empty_file() {
        use tar::EntryType::{Directory, Regular, Symlink};
        let dest_dir = tempfile::tempdir().unwrap();
        let dest = dest_dir.path().join("bbr");
        fs::write(&dest, b"old binary").unwrap();

        // A directory, a symlink and an empty file all named `bbr`: none may
        // replace the installed binary.
        let archive = tar_gz(&[
            ("pkg/bbr", Directory, b""),
            ("link/bbr", Symlink, b""),
            ("empty/bbr", Regular, b""),
        ]);
        let found = extract_from_tar_gz(&archive, dest_dir.path(), &dest, "bbr").unwrap();
        assert!(!found, "non-regular or empty entries are not a binary");
        assert_eq!(fs::read(&dest).unwrap(), b"old binary");

        // A real file later in the archive is still found and installed.
        let archive = tar_gz(&[
            ("pkg/bbr", Directory, b""),
            ("empty/bbr", Regular, b""),
            ("bbr-x86_64/bbr", Regular, b"new binary"),
        ]);
        let found = extract_from_tar_gz(&archive, dest_dir.path(), &dest, "bbr").unwrap();
        assert!(found);
        assert_eq!(fs::read(&dest).unwrap(), b"new binary");
    }
}
