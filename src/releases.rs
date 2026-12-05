//! Finding and downloading an app's newest version, from where it's
//! published (its `sourceUrl`): its repository's releases (on GitHub,
//! Codeberg or gitea.com: see `Forge`), an updater feed, or a zsync file.
//!
//! - A repository: only the latest release counts (the site's "latest":
//!   not a draft or a pre-release), or for an app that includes
//!   pre-releases (see `App::pre_releases`), the newest release with a file
//!   for it, pre-release or not. Its file is picked by the app's
//!   `assetPattern`, or else by the name of the newest installed file with
//!   its version swapped for `*`.
//! - An updater feed: the `latest-linux.yml` (say) that Electron's updater
//!   reads, published wherever the app's releases are (see `Feed`). It
//!   says the latest version, and its files with their SHA-512s. Its file
//!   is picked by the app's `assetPattern`, or else it's the feed's AppImage.
//! - A zsync file (`App.AppImage.zsync`): what an AppImage's own update
//!   information often points to (see `Zsync`). Its header says where the
//!   latest file is, and its SHA-1, but not its version: that's read from
//!   the file once it's downloaded. (Only the header's read: the file is
//!   downloaded whole, not pieced together from the installed one.)
//!
//! Whether that file is new is decided without downloading it: the
//! release file's checksum (GitHub's SHA-256, the feed's SHA-512, or the
//! zsync file's SHA-1) is compared with the installed files' (see
//! [`decide`]), else its version. (Codeberg's and gitea.com's release
//! files have no checksums: the site's id for the file tells instead.)

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gio, glib};
use soup::prelude::*;

use crate::state::App;
use crate::version;

/// The latest release's file for an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release's tag, without a leading `v`. Empty when its source
    /// doesn't say (a zsync file): the file says, once it's downloaded.
    pub version: String,
    /// When it was published, e.g. `2026-11-06T00:48:33Z`.
    pub published: String,
    /// Its page on its repository's site, which says what changed.
    pub page: Option<String>,
    pub file_name: String,
    pub url: String,
    pub size: u64,
    /// Its repository's site's id for the file: a new upload gets a new
    /// one, even under the same tag. (A feed's files have none.)
    pub asset_id: Option<u64>,
    /// SHA-256 of the file, as lowercase hex: GitHub's (only for files
    /// uploaded since it started recording it, in 2025), or an older feed's.
    pub sha256: Option<String>,
    /// SHA-512 of the file, as lowercase hex: a feed's.
    pub sha512: Option<String>,
    /// SHA-1 of the file, as lowercase hex: a zsync file's.
    pub sha1: Option<String>,
}

impl Release {
    /// Its version, to show; `unknown` if its source doesn't say.
    pub fn version_or<'a>(&'a self, unknown: &'a str) -> &'a str {
        if self.version.is_empty() { unknown } else { &self.version }
    }
}

/// What checking found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A file that isn't installed, and isn't older than what is.
    Newer(Release),
    /// Up to date: the installed version that's the latest release (or newer).
    UpToDate(String),
}

/// Where to look for an app's releases, copied out of the library so a
/// check doesn't hold on to it while waiting for the network.
#[derive(Debug, Clone)]
pub struct Source {
    kind: SourceKind,
    /// Which release file is the app's, e.g. `photocraft-*-x86_64.AppImage`.
    /// `None`: the release's AppImage (see `choose`).
    pattern: Option<String>,
}

#[derive(Debug, Clone)]
enum SourceKind {
    /// A repository's releases: its site, its API address
    /// (`…/repos/owner/repo`), and whether pre-releases count.
    Repository { forge: Forge, api: String, pre_releases: bool },
    /// An updater feed's address (see `Feed`).
    Feed(String),
    /// A zsync file's address (see `Zsync`).
    Zsync(String),
}

impl Source {
    /// `Err`: why this app's releases can't be checked.
    pub fn of(app: &App) -> Result<Source, &'static str> {
        let url = app.source_url.as_deref().ok_or(NO_SOURCE)?;
        let newest = app.versions.last().ok_or("It has no versions")?;
        // A release is one file; this app's versions are folders of them.
        if newest.file_name.contains('/') {
            return Err("Apps added as a folder can't be updated from releases yet");
        }
        // (A feed or a zsync file says which file is its AppImage: no
        // pattern's needed.)
        let pattern = app.asset_pattern.clone().or_else(|| repository(url).map(|_| default_pattern(newest)));
        Ok(Source::of_url(url, pattern).ok_or(NOT_A_SOURCE)?.with_pre_releases(app.pre_releases))
    }

    /// Pre-releases count too (see `App::pre_releases`): for a repository,
    /// the only source that has them.
    pub fn with_pre_releases(mut self, on: bool) -> Source {
        if let SourceKind::Repository { pre_releases, .. } = &mut self.kind {
            *pre_releases = on;
        }
        self
    }

    /// For a source's address (see `source_address`), and the pattern its
    /// app's file has, if it's known. `None`: it isn't one.
    pub fn of_url(url: &str, pattern: Option<String>) -> Option<Source> {
        if let Some((forge, owner, repo)) = Forge::of(url) {
            let api = forge.api(owner, repo);
            return Some(Source { kind: SourceKind::Repository { forge, api, pre_releases: false }, pattern });
        }
        if is_zsync(url) {
            return Some(Source { kind: SourceKind::Zsync(url.to_string()), pattern });
        }
        is_feed(url).then(|| Source { kind: SourceKind::Feed(url.to_string()), pattern })
    }
}

/// Why an app without a source can't be checked for updates.
pub const NO_SOURCE: &str = "It doesn't say where its releases are published";

/// Why an address isn't a source updates can be checked from.
pub const NOT_A_SOURCE: &str =
    "Its source isn't a GitHub or Codeberg repository, an update feed (https://…-linux.yml) or a zsync file (https://….zsync), so it can't be checked";

/// A source's address as it's kept: a repository's (any page of it means
/// it: see `repository`), an updater feed's (see `is_feed`), or a
/// zsync file's (see `is_zsync`). `None`: it's none of these, so updates
/// can't come from it.
pub fn source_address(url: &str) -> Option<String> {
    let url = url.trim();
    repository(url).or_else(|| (is_feed(url) || is_zsync(url)).then(|| url.to_string()))
}

/// Whether a source says which file is the app's, so it needs no release
/// file pattern: an updater feed, or a zsync file.
pub fn names_its_file(url: &str) -> bool {
    is_feed(url) || is_zsync(url)
}

/// Whether a source is a zsync file's address (see `Zsync`): a secure web
/// address of a `.zsync` file, like `https://example.com/App.AppImage.zsync`.
/// (Only `https`, as for feeds: see `is_feed`.)
pub fn is_zsync(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    path.starts_with("https://") && path.ends_with(".zsync")
}

/// Whether a source is an updater feed's address (see `Feed`): a secure
/// web address of a `.yml` file, like `https://example.com/app/latest-linux.yml`.
/// (Only `https`: over plain `http`, the file and the checksum the feed
/// gives for it could both be changed on the way.)
pub fn is_feed(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    path.starts_with("https://") && (path.ends_with(".yml") || path.ends_with(".yaml"))
}

/// What to call a source in a few words: a repository's `owner/repo`, a
/// feed's site (`download.example.com`).
pub fn source_title(url: &str) -> String {
    if let Some((_, owner, repo)) = Forge::of(url) {
        return format!("{owner}/{repo}");
    }
    glib::Uri::parse(url, glib::UriFlags::NONE).ok().and_then(|uri| uri.host()).map(String::from).unwrap_or_else(|| url.to_string())
}

/// The release file pattern for an app that has none of its own: its
/// newest version's file name, with `*` for the version
/// (`App-2.0-x86_64.AppImage` -> `App-*-x86_64.AppImage`).
pub fn default_pattern(newest: &crate::state::Version) -> String {
    newest.file_name.replacen(&newest.version_name, "*", 1)
}

/// Any page of a repository on a site releases are checked on (see
/// `Forge`) -> the repository's own address
/// (`https://codeberg.org/owner/app/releases` -> `https://codeberg.org/owner/app`).
pub fn repository(url: &str) -> Option<String> {
    let (forge, owner, repo) = Forge::of(url)?;
    Some(format!("https://{}/{owner}/{repo}", forge.host()))
}

/// A site that hosts repositories, whose releases an app can be updated
/// from. Known by its address: Codeberg (which runs Forgejo) and gitea.com
/// answer as Gitea does, with an API much like GitHub's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forge {
    GitHub,
    Codeberg,
    Gitea,
}

impl Forge {
    const ALL: [Forge; 3] = [Forge::GitHub, Forge::Codeberg, Forge::Gitea];

    fn host(self) -> &'static str {
        match self {
            Forge::GitHub => "github.com",
            Forge::Codeberg => "codeberg.org",
            Forge::Gitea => "gitea.com",
        }
    }

    /// What to call it.
    pub fn name(self) -> &'static str {
        match self {
            Forge::GitHub => "GitHub",
            Forge::Codeberg => "Codeberg",
            Forge::Gitea => "Gitea",
        }
    }

    /// The site, owner and repository any page of a repository is on.
    pub fn of(url: &str) -> Option<(Forge, &str, &str)> {
        let rest = url.trim().strip_prefix("https://").or_else(|| url.trim().strip_prefix("http://"))?;
        let rest = rest.strip_prefix("www.").unwrap_or(rest);
        let forge = Forge::ALL.into_iter().find(|forge| rest.strip_prefix(forge.host()).is_some_and(|after| after.starts_with('/')))?;
        let mut parts = rest[forge.host().len()..].split(['/', '?', '#']).filter(|p| !p.is_empty());
        let owner = parts.next()?;
        let repo = parts.next()?.trim_end_matches(".git");
        (!repo.is_empty()).then_some((forge, owner, repo))
    }

    /// Its API's address for a repository.
    fn api(self, owner: &str, repo: &str) -> String {
        match self {
            Forge::GitHub => format!("https://api.github.com/repos/{owner}/{repo}"),
            Forge::Codeberg | Forge::Gitea => format!("https://{}/api/v1/repos/{owner}/{repo}", self.host()),
        }
    }
}

/// Ask where the app's published for its latest release's file. Downloads
/// only the release's description (or the feed), not the file.
pub async fn latest(source: &Source) -> Result<Release, String> {
    match &source.kind {
        SourceKind::Repository { forge, api, pre_releases } => latest_in_repository(*forge, api, *pre_releases, source.pattern.as_deref()).await,
        SourceKind::Feed(url) => latest_in_feed(url, source.pattern.as_deref()).await,
        SourceKind::Zsync(url) => latest_from_zsync(url).await,
    }
}

/// How many of a repository's newest releases are looked through for one
/// with the app's file, when pre-releases count (one page of them).
const RELEASES_LOOKED_AT: usize = 30;

/// The latest release in a repository (see `pick`): its "latest", a full
/// release, or with `pre_releases`, the newest with a file for the app.
/// (Codeberg and gitea.com answer as GitHub does, but for how many
/// releases a page has.)
async fn latest_in_repository(forge: Forge, api: &str, pre_releases: bool, pattern: Option<&str>) -> Result<Release, String> {
    let api_url = match (pre_releases, forge) {
        (true, Forge::GitHub) => format!("{api}/releases?per_page={RELEASES_LOOKED_AT}"),
        (true, _) => format!("{api}/releases?limit={RELEASES_LOOKED_AT}"),
        (false, _) => format!("{api}/releases/latest"),
    };
    let body = forge_get(forge, &api_url, pre_releases).await?;
    let site = forge.name();
    let answer: serde_json::Value = serde_json::from_slice(&body).map_err(|e| format!("{site}'s answer couldn't be read: {e}"))?;
    if !pre_releases {
        return pick(&answer, pattern);
    }
    newest_with_file(forge, answer.as_array().map(Vec::as_slice).unwrap_or_default(), pattern)
}

/// Of releases, newest first (as the site lists them), the first that
/// isn't a draft and has the app's file (see `pick`). If none has, why the
/// newest hasn't.
fn newest_with_file(forge: Forge, releases: &[serde_json::Value], pattern: Option<&str>) -> Result<Release, String> {
    let mut first_problem = None;
    for release in releases.iter().filter(|release| release["draft"].as_bool() != Some(true)) {
        match pick(release, pattern) {
            Ok(found) => return Ok(found),
            Err(why) => {
                first_problem.get_or_insert(why);
            }
        }
    }
    Err(first_problem.unwrap_or_else(|| format!("{} has no published release for it", forge.name())))
}

/// A repository site's answer at `api_url`, or why there isn't one.
/// `listing`: it's the list of releases, not the latest full one.
/// (GitHub's limit reached: not asked till it resets. See `github_limited`.)
async fn forge_get(forge: Forge, api_url: &str, listing: bool) -> Result<glib::Bytes, String> {
    if let (Forge::GitHub, Some(reset)) = (forge, github_limited()) {
        return Err(github_limit_message(reset));
    }
    let message = soup::Message::new("GET", api_url).map_err(|e| e.to_string())?;
    if let (Forge::GitHub, Some(headers)) = (forge, message.request_headers()) {
        headers.append("Accept", "application/vnd.github+json");
    }
    let body = session().send_and_read_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    let site = forge.name();
    let status = message.status().into_glib();
    if forge == Forge::GitHub {
        let headers = message.response_headers();
        let header = |name: &str| headers.as_ref().and_then(|headers| headers.one(name)).map(|value| value.to_string());
        let says_limit = String::from_utf8_lossy(&body).to_ascii_lowercase().contains("rate limit");
        let limit = GitHubAnswer {
            status,
            remaining: header("x-ratelimit-remaining"),
            reset: header("x-ratelimit-reset"),
            retry_after: header("retry-after"),
            says_limit,
        };
        if let Some(reset) = limit.limited_until(unix_now()) {
            let path = github_limit_path();
            let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")));
            let _ = std::fs::write(&path, reset.to_string());
            return Err(github_limit_message(reset));
        }
    }
    match (status, forge) {
        (200, _) => Ok(body),
        (404, _) if listing => Err(format!("{site} has no such repository")),
        // (The "latest" is never a pre-release, nor a draft.)
        (404, _) => Err(format!("{site} has no full release for it: if it only publishes pre-releases, turn on Include pre-releases")),
        (429, _) => Err(format!("{site}'s limit on checks was reached; try again later")),
        (code, _) => Err(format!("{site} answered “{code} {}”", message.reason_phrase().unwrap_or_default())),
    }
}

/// Where it's kept when GitHub's limit on checks resets, once it's been
/// reached (Unix time): beside the library's file, so the timer, the
/// window and the command line all wait for it, rather than each being
/// refused in turn. (Without signing in, GitHub allows 60 checks an hour
/// from one address: shared with anything else checking from it.)
fn github_limit_path() -> PathBuf {
    crate::state::file_path().with_file_name("github-limit")
}

/// If GitHub's limit on checks is reached: when it resets (Unix time).
pub fn github_limited() -> Option<i64> {
    let reset: i64 = std::fs::read_to_string(github_limit_path()).ok()?.trim().parse().ok()?;
    (reset > unix_now()).then_some(reset)
}

/// Why a source can't be checked yet, if it's on GitHub and GitHub's limit
/// is reached (see `github_limited`).
pub fn github_wait(source: &Source) -> Option<String> {
    matches!(source.kind, SourceKind::Repository { forge: Forge::GitHub, .. }).then(github_limited).flatten().map(github_limit_message)
}

fn github_limit_message(reset: i64) -> String {
    let at = glib::DateTime::from_unix_local(reset).ok().and_then(|time| time.format("%H:%M").ok());
    match at {
        Some(at) => format!("GitHub's limit on checks is reached until {at}: apps released there are checked again then"),
        None => "GitHub's limit on checks is reached: apps released there are checked again later".into(),
    }
}

fn unix_now() -> i64 {
    glib::real_time() / 1_000_000
}

/// What says, in an answer from GitHub, whether its limit's been reached.
#[derive(Debug, Default)]
struct GitHubAnswer {
    status: i32,
    /// `x-ratelimit-remaining`: how many checks are left this hour.
    remaining: Option<String>,
    /// `x-ratelimit-reset`: when the hour's up (Unix time).
    reset: Option<String>,
    /// `retry-after`: how many seconds to wait (for its limit on checks
    /// close together).
    retry_after: Option<String>,
    /// Its message says it's a rate limit.
    says_limit: bool,
}

impl GitHubAnswer {
    /// If it was refused for GitHub's limit: when to ask again. (A 403
    /// can also be a refusal for something else: only one that says none
    /// are left, or to wait, or that it's a limit, counts.)
    fn limited_until(&self, now: i64) -> Option<i64> {
        let number = |value: &Option<String>| value.as_deref().and_then(|value| value.trim().parse::<i64>().ok());
        let none_left = number(&self.remaining) == Some(0);
        let limited = self.status == 429 || (self.status == 403 && (none_left || self.retry_after.is_some() || self.says_limit));
        if !limited {
            return None;
        }
        if let Some(seconds) = number(&self.retry_after) {
            return Some(now + seconds.max(1));
        }
        match (none_left, number(&self.reset)) {
            // (At least a minute: this computer's clock may be ahead.)
            (true, Some(reset)) => Some(reset.max(now + 60)),
            // GitHub's advice for a limit with no time given: a minute.
            (false, _) if self.says_limit => Some(now + 60),
            _ => Some(now + 60 * 60),
        }
    }
}

/// The most a feed is read: feeds are small, and anything bigger is
/// something else.
const MAX_FEED: usize = 1 << 20;

/// Read an updater feed (see `Feed`) for its latest file.
async fn latest_in_feed(url: &str, pattern: Option<&str>) -> Result<Release, String> {
    let message = soup::Message::new("GET", url).map_err(|e| e.to_string())?;
    let body = session().send_and_read_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    match message.status().into_glib() {
        200 => {}
        404 => return Err("Its update feed isn't there (the server answered “404 Not Found”)".into()),
        429 => return Err("Its update feed's server is getting too many checks; try again later".into()),
        code => return Err(format!("Its update feed's server answered “{code} {}”", message.reason_phrase().unwrap_or_default())),
    }
    if body.len() > MAX_FEED {
        return Err("Its update feed is too big to be one".into());
    }
    let text = std::str::from_utf8(&body).map_err(|_| "Its update feed isn't text".to_string())?;
    Feed::parse(text)?.release(url, pattern)
}

/// How much of a zsync file is read for its header (see `Zsync`): the rest
/// is its blocks' checksums, which aren't needed.
const MAX_ZSYNC_HEADER: usize = 64 << 10;

/// Read a zsync file's header (see `Zsync`) for the latest file: only its
/// start is downloaded.
async fn latest_from_zsync(url: &str) -> Result<Release, String> {
    let message = soup::Message::new("GET", url).map_err(|e| e.to_string())?;
    if let Some(headers) = message.request_headers() {
        headers.append("Range", &format!("bytes=0-{}", MAX_ZSYNC_HEADER - 1));
    }
    let stream = session().send_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    match message.status().into_glib() {
        200 | 206 => {}
        404 => return Err("Its zsync file isn't there (the server answered “404 Not Found”)".into()),
        429 => return Err("Its zsync file's server is getting too many checks; try again later".into()),
        code => return Err(format!("Its zsync file's server answered “{code} {}”", message.reason_phrase().unwrap_or_default())),
    }
    // Read until the header's end (a blank line), as far as it may go:
    // a server that sends the whole file anyway is cut off.
    let mut header = Vec::new();
    while header.len() < MAX_ZSYNC_HEADER && !header.windows(2).any(|pair| pair == b"\n\n") {
        let bytes = stream.read_bytes_future(MAX_ZSYNC_HEADER - header.len(), glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            break;
        }
        header.extend_from_slice(&bytes);
    }
    let _ = stream.close_future(glib::Priority::DEFAULT).await;
    let end = header.windows(2).position(|pair| pair == b"\n\n").ok_or("Its zsync file has no header Entwine can read")?;
    let text = std::str::from_utf8(&header[..end]).map_err(|_| "Its zsync file's header isn't text".to_string())?;
    Zsync::parse(text)?.release(url)
}

/// A zsync file's header: `Key: value` lines, then a blank line, then the
/// checksums of its file's blocks (for piecing the file together from an
/// older one, which Entwine doesn't do).
///
/// ```text
/// zsync: 0.6.2
/// Filename: App-x86_64.AppImage
/// MTime: Tue, 01 Dec 2026 10:00:00 +0000
/// Blocksize: 2048
/// Length: 104857600
/// Hash-Lengths: 2,2,5
/// URL: App-x86_64.AppImage
/// SHA-1: 2fd4e1c67a2d28fced849ee1bb76e7391b93eb12
/// ```
#[derive(Debug, Default, PartialEq, Eq)]
struct Zsync {
    file_name: Option<String>,
    modified: Option<String>,
    length: Option<u64>,
    url: Option<String>,
    sha1: Option<String>,
}

impl Zsync {
    fn parse(header: &str) -> Result<Zsync, String> {
        let mut zsync = Zsync::default();
        let mut versioned = false;
        for line in header.lines() {
            let Some((key, value)) = line.split_once(':') else { continue };
            let value = value.trim().to_string();
            match key.trim() {
                "zsync" => versioned = true,
                "Filename" => zsync.file_name = Some(value),
                "MTime" => zsync.modified = Some(value),
                "Length" => zsync.length = value.parse().ok(),
                "URL" => zsync.url = Some(value),
                "SHA-1" => zsync.sha1 = Some(value.to_ascii_lowercase()),
                _ => {}
            }
        }
        if !versioned {
            return Err("It isn't a zsync file".into());
        }
        if !zsync.sha1.as_ref().is_some_and(|sha1| sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err("Its zsync file doesn't give the file's SHA-1".into());
        }
        Ok(zsync)
    }

    /// The latest file it describes, to download from where it says
    /// (relative to the zsync file at `url`), else from beside it, named
    /// like it without `.zsync`.
    fn release(self, url: &str) -> Result<Release, String> {
        let own_name = file_name_of(url);
        let beside = own_name.strip_suffix(".zsync").unwrap_or(&own_name).to_string();
        let relative = self.url.clone().unwrap_or_else(|| glib::Uri::escape_string(&beside, None, false).to_string());
        let download = glib::Uri::resolve_relative(Some(url), &relative, glib::UriFlags::NONE).map_err(|e| format!("Its zsync file gives an unusable address: {e}"))?;
        let file_name = self.file_name.filter(|name| !name.is_empty()).unwrap_or_else(|| file_name_of(&download));
        if !crate::state::is_plain(&file_name) {
            return Err(format!("Its zsync file gives an unusable file name: {file_name}"));
        }
        let published = self
            .modified
            .and_then(|time| soup::date_time_new_from_http_string(&time))
            .and_then(|time| time.to_utc().ok()?.format_iso8601().ok())
            .map(|time| time.to_string())
            .unwrap_or_default();
        Ok(Release {
            version: String::new(),
            published,
            page: None,
            file_name,
            url: download.to_string(),
            size: self.length.unwrap_or(0),
            asset_id: None,
            sha256: None,
            sha512: None,
            sha1: self.sha1,
        })
    }
}

/// An updater feed, as Electron's updater (`electron-updater`) publishes
/// and reads it, wherever an app's releases are (`latest-linux.yml`, say):
///
/// ```yaml
/// version: 1.2.3
/// files:
///   - url: App-1.2.3-x86_64.AppImage
///     sha512: g47Xcse1…==
///     size: 250703060
/// releaseDate: '2026-12-01T02:07:49.803Z'
/// ```
///
/// (Older ones give `sha2:`, a SHA-256, and some just `path:` and
/// `sha512:` for their one file.) Read for those fields alone: it's YAML,
/// but only ever this shape of it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Feed {
    version: Option<String>,
    release_date: Option<String>,
    files: Vec<FeedFile>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct FeedFile {
    url: String,
    /// As the feed gives it: base64.
    sha512: Option<String>,
    /// As the feed gives it: hex.
    sha2: Option<String>,
    size: Option<u64>,
}

impl Feed {
    fn parse(text: &str) -> Result<Feed, String> {
        let mut feed = Feed::default();
        // Its one file, the old way (`path:` and `sha512:` at the top).
        let mut only = FeedFile::default();
        let mut in_files = false;
        for line in text.lines() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let top = trimmed.len() == line.len();
            let (item, entry) = match trimmed.strip_prefix("- ") {
                Some(rest) => (true, rest),
                None => (false, trimmed),
            };
            let Some((key, value)) = entry.split_once(':') else { continue };
            let value = unquote(value);
            if top {
                in_files = key == "files";
                match key {
                    "version" => feed.version = Some(value),
                    "releaseDate" => feed.release_date = Some(value),
                    "path" => only.url = value,
                    "sha512" => only.sha512 = Some(value),
                    "sha2" => only.sha2 = Some(value),
                    _ => {}
                }
                continue;
            }
            if !in_files {
                continue;
            }
            if item {
                feed.files.push(FeedFile::default());
            }
            let Some(file) = feed.files.last_mut() else { continue };
            match key.trim() {
                "url" => file.url = value,
                "sha512" => file.sha512 = Some(value),
                "sha2" => file.sha2 = Some(value),
                "size" => file.size = value.parse().ok(),
                _ => {}
            }
        }
        if feed.files.is_empty() && !only.url.is_empty() {
            feed.files.push(only);
        }
        feed.files.retain(|file| !file.url.is_empty());
        if feed.version.is_none() {
            return Err("Its update feed doesn't say what the latest version is".into());
        }
        Ok(feed)
    }

    /// The release it describes: its file picked by `pattern`, or else its
    /// AppImage (see `choose`), to download from where the feed (`url`) is.
    fn release(self, url: &str, pattern: Option<&str>) -> Result<Release, String> {
        let version = crate::inspect::normalize_version(self.version.as_deref().unwrap_or_default());
        let name = |file: &FeedFile| file_name_of(&file.url);
        let file = choose(&self.files, name, pattern, &version)?.clone();
        let file_name = name(&file);
        if !crate::state::is_plain(&file_name) {
            return Err(format!("Version {version}'s file has an unusable name: {file_name}"));
        }
        let download = glib::Uri::resolve_relative(Some(url), &file.url, glib::UriFlags::NONE)
            .map_err(|e| format!("Version {version}'s file has an unusable address: {e}"))?;
        let sha512 = match &file.sha512 {
            Some(base64) => Some(hex(&glib::base64_decode(base64))).filter(|hex| hex.len() == 128),
            None => None,
        };
        if file.sha512.is_some() && sha512.is_none() {
            return Err(format!("Version {version}'s SHA-512 in the feed can't be read"));
        }
        Ok(Release {
            published: self.release_date.unwrap_or_default(),
            page: None,
            file_name,
            url: download.to_string(),
            size: file.size.unwrap_or(0),
            asset_id: None,
            sha256: file.sha2.map(|sha| sha.to_ascii_lowercase()),
            sha512,
            sha1: None,
            version,
        })
    }
}

/// A YAML value as written: without its quotes, if it has them.
fn unquote(value: &str) -> String {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner.to_string();
        }
    }
    value.to_string()
}

/// A file's name, from its address (relative or not), without any query.
fn file_name_of(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    glib::Uri::unescape_string(name, None::<&str>).map_or_else(|| name.to_string(), |name| name.to_string())
}

/// Bytes as lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The part of `latest` that reads a repository site's answer (GitHub's,
/// or Gitea's: the same, without checksums).
///
/// The app's file is the one named like `pattern`. Without one, it's the
/// release's AppImage: the only one, or of several, the only one for this
/// computer's processor (named `x86_64`, `amd64`...).
fn pick(release: &serde_json::Value, pattern: Option<&str>) -> Result<Release, String> {
    let tag = release["tag_name"].as_str().ok_or("The latest release has no tag")?;
    let version = crate::inspect::normalize_version(tag);
    let assets = release["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let name = |asset: &serde_json::Value| asset["name"].as_str().unwrap_or_default().to_string();
    let asset = choose(assets, name, pattern, &version)?;
    let file_name = asset["name"].as_str().unwrap_or_default().to_string();
    if !crate::state::is_plain(&file_name) {
        return Err(format!("Release {version}'s file has an unusable name: {file_name}"));
    }
    Ok(Release {
        published: release["published_at"].as_str().unwrap_or_default().to_string(),
        page: release["html_url"].as_str().map(str::to_string),
        file_name,
        url: asset["browser_download_url"].as_str().ok_or("The release file has no download link")?.to_string(),
        size: asset["size"].as_u64().unwrap_or(0),
        asset_id: Some(asset["id"].as_u64().ok_or("The release file has no id")?),
        sha256: asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_ascii_lowercase),
        sha512: None,
        sha1: None,
        version,
    })
}

/// Which of a release's `files` is the app's: the one named like
/// `pattern`. Without one, its AppImage: the only one, or of several, the
/// only one for this computer's processor (named `x86_64`, `amd64`...).
fn choose<'a, T>(files: &'a [T], name: impl Fn(&T) -> String, pattern: Option<&str>, version: &str) -> Result<&'a T, String> {
    if let Some(pattern) = pattern {
        return files.iter().find(|file| matches(pattern, &name(file))).ok_or_else(|| format!("Version {version} has no file named like {pattern}"));
    }
    let lower = |file: &T| name(file).to_lowercase();
    let appimages: Vec<&T> = files.iter().filter(|file| lower(file).ends_with(".appimage")).collect();
    let for_here: Vec<&T> = appimages.iter().copied().filter(|file| this_processor().iter().any(|arch| lower(file).contains(arch))).collect();
    match (&appimages[..], &for_here[..]) {
        ([one], _) | (_, [one]) => Ok(*one),
        ([], _) => Err(format!("Version {version} has no AppImage, so its release file pattern has to say which file is the app")),
        _ => Err(format!("Version {version} has several AppImages, so its release file pattern has to say which")),
    }
}

/// Is the release's file already installed, or older than what is? In order:
///
/// 1. The same file is installed (same SHA-256, SHA-512 or SHA-1, or
///    downloaded from the same release file): up to date. So is a file
///    that turned out older than what's installed (see `App::older_file`).
/// 2. The tag is a version, and an installed version is the same or newer:
///    up to date. (No downgrades, and no "update" to another build of the
///    same version, e.g. a file that was dropped in rather than downloaded.)
/// 3. Otherwise it's new. That includes a rebuilt release under the same
///    tag (`continuous`, `nightly`): it's a different file.
///
/// Only compares the SHA-256s of installed files that have one worked out:
/// the caller does that first (see [`needs_hashing`]).
pub fn decide(release: Release, app: &App) -> Found {
    let same_file = app.versions.iter().find(|v| match (&release.sha256, &release.sha512, &release.sha1, release.asset_id) {
        (Some(sha256), ..) => v.sha256.as_ref() == Some(sha256),
        (None, Some(sha512), ..) => v.sha512.as_ref() == Some(sha512),
        (None, None, Some(sha1), _) => v.sha1.as_ref() == Some(sha1),
        (None, None, None, Some(id)) => v.asset_id == Some(id),
        (None, None, None, None) => false,
    });
    if let Some(v) = same_file {
        return Found::UpToDate(v.version_name.clone());
    }
    if release.sha1.is_some() && release.sha1 == app.older_file
        && let Some(newest) = app.versions.last()
    {
        return Found::UpToDate(newest.version_name.clone());
    }
    let same_or_newer = app
        .versions
        .iter()
        .rev()
        .find(|v| matches!(version::compare(&release.version, &v.version_name), Some(Ordering::Less | Ordering::Equal)));
    match same_or_newer {
        Some(v) => Found::UpToDate(v.version_name.clone()),
        None => Found::Newer(release),
    }
}

/// The checksum `decide` compares (`Sha256`, else `Sha512`, else `Sha1`), if it needs
/// that of any installed file that doesn't have one yet. (Not of an
/// unpacked version: its AppImage is gone, so its version tells.)
pub fn needs_hashing(release: &Release, app: &App) -> Option<glib::ChecksumType> {
    let lacks = |missing: fn(&crate::state::Version) -> bool| app.versions.iter().any(|v| missing(v) && !v.missing && !v.unpacked);
    if release.sha256.is_some() {
        lacks(|v| v.sha256.is_none()).then_some(glib::ChecksumType::Sha256)
    } else if release.sha512.is_some() {
        lacks(|v| v.sha512.is_none()).then_some(glib::ChecksumType::Sha512)
    } else if release.sha1.is_some() {
        lacks(|v| v.sha1.is_none()).then_some(glib::ChecksumType::Sha1)
    } else {
        None
    }
}

/// The version name to install a release under: its tag, unless the app
/// already has a version by that name (a rebuilt release under the same
/// tag), then with when it was published added, e.g.
/// `continuous-2026-11-06-004833`.
pub fn version_name(release: &Release, app: &App) -> String {
    if !app.versions.iter().any(|v| v.version_name == release.version) {
        return release.version.clone();
    }
    let digits: String = release.published.chars().filter(char::is_ascii_digit).collect();
    match (digits.get(0..8), digits.get(8..14)) {
        (Some(date), Some(time)) => format!("{}-{}-{}-{}-{time}", release.version, &date[0..4], &date[4..6], &date[6..8]),
        _ => format!("{}-{}", release.version, release.asset_id.unwrap_or_default()),
    }
}

/// The names this computer's processor goes by in file names.
fn this_processor() -> &'static [&'static str] {
    match std::env::consts::ARCH {
        "x86_64" => &["x86_64", "x86-64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        "x86" => &["i386", "i686", "x86"],
        _ => &[],
    }
}

/// Does `name` match `pattern`, where `*` stands for any text and `?` for
/// any one character? Ignores case (`.AppImage` vs `.appimage`).
pub fn matches(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), name.to_lowercase().chars().collect());
    // ok[j]: the pattern so far matches the first j characters of the name.
    let mut ok = vec![false; n.len() + 1];
    ok[0] = true;
    for &pc in &p {
        let mut next = vec![false; n.len() + 1];
        for j in 0..=n.len() {
            next[j] = match pc {
                '*' => ok[j] || (j > 0 && next[j - 1]),
                '?' => j > 0 && ok[j - 1],
                c => j > 0 && ok[j - 1] && n[j - 1] == c,
            };
        }
        ok = next;
    }
    ok[n.len()]
}

/// The folder downloads go in, until they're moved into the library (and
/// archives are unpacked in: see `ops::addition_for`).
pub fn downloads() -> PathBuf {
    // (Never the real one in tests, as for `state::file_path`.)
    if cfg!(test) {
        return std::env::temp_dir().join(format!("entwine-test-downloads-{}", std::process::id()));
    }
    glib::user_cache_dir().join(crate::APP_NAME).join("downloads")
}

/// Delete what's left in the downloads folder: files whose Add to Library
/// form was closed, or whose download was cut short. Only while nothing
/// is downloading (at startup).
pub fn clear_downloads() {
    let _ = std::fs::remove_dir_all(downloads());
}

/// Download a release's file into the cache folder, reporting progress
/// (0.0 to 1.0). Returns where it is; the caller moves it into the library.
pub async fn download(release: &Release, progress: impl Fn(f64)) -> Result<PathBuf, String> {
    // Only over `https`: a feed may name its file by a plain `http` address,
    // and needn't give a checksum to check it by.
    if !release.url.to_ascii_lowercase().starts_with("https://") {
        return Err(format!("It's to be downloaded over an insecure connection ({}), so it isn't", release.url));
    }
    let folder = downloads();
    std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
    let path = folder.join(&release.file_name);
    let result = download_to(release, &path, progress).await;
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    result.map(|()| path)
}

async fn download_to(release: &Release, path: &std::path::Path, progress: impl Fn(f64)) -> Result<(), String> {
    let message = soup::Message::new("GET", &release.url).map_err(|e| e.to_string())?;
    let input = session().send_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    if message.status() != soup::Status::Ok {
        return Err(format!("The download failed: “{} {}”", message.status().into_glib(), message.reason_phrase().unwrap_or_default()));
    }
    let output = gio::File::for_path(path)
        .replace_future(None, false, gio::FileCreateFlags::REPLACE_DESTINATION, glib::Priority::DEFAULT)
        .await
        .map_err(|e| e.to_string())?;
    let mut done = 0u64;
    loop {
        let chunk = input.read_bytes_future(256 * 1024, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
        if chunk.is_empty() {
            break;
        }
        done += chunk.len() as u64;
        output.write_all_future(chunk, glib::Priority::DEFAULT).await.map_err(|(_, e)| e.to_string())?;
        if release.size > 0 {
            progress(done as f64 / release.size as f64);
        }
    }
    output.close_future(glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn session() -> soup::Session {
    let session = soup::Session::new();
    // GitHub refuses requests without one.
    session.set_user_agent(crate::DISPLAY_NAME);
    session.set_timeout(30);
    session
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn githubs_limit_is_told_from_its_answer() {
        let now = 1_000_000;
        let answer = |status, remaining: Option<&str>, reset: Option<&str>, retry_after: Option<&str>, says_limit| GitHubAnswer {
            status,
            remaining: remaining.map(String::from),
            reset: reset.map(String::from),
            retry_after: retry_after.map(String::from),
            says_limit,
        };
        assert_eq!(answer(200, Some("59"), Some("1001000"), None, false).limited_until(now), None);
        assert_eq!(answer(403, Some("0"), Some("1001000"), None, true).limited_until(now), Some(1_001_000), "till it resets");
        assert_eq!(answer(403, Some("0"), Some("999000"), None, false).limited_until(now), Some(now + 60), "a clock ahead of GitHub's");
        assert_eq!(answer(403, Some("12"), None, Some("30"), true).limited_until(now), Some(now + 30), "checks too close together");
        assert_eq!(answer(403, None, None, None, true).limited_until(now), Some(now + 60));
        assert_eq!(answer(429, None, None, None, false).limited_until(now), Some(now + 3600));
        assert_eq!(answer(403, Some("40"), Some("1001000"), None, false).limited_until(now), None, "refused for something else");
    }

    #[test]
    fn githubs_limit_holds_off_only_github() {
        let path = github_limit_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let github = Source::of_url("https://github.com/a/b", None).unwrap();
        let codeberg = Source::of_url("https://codeberg.org/a/b", None).unwrap();
        assert_eq!(github_wait(&github), None);
        std::fs::write(&path, (unix_now() + 600).to_string()).unwrap();
        assert!(github_wait(&github).unwrap().contains("GitHub's limit on checks is reached until"));
        assert_eq!(github_wait(&codeberg), None);
        std::fs::write(&path, (unix_now() - 1).to_string()).unwrap();
        assert_eq!(github_wait(&github), None, "once it's reset");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn repository_urls() {
        assert_eq!(repository("https://github.com/storytold/photocraft/issues").as_deref(), Some("https://github.com/storytold/photocraft"));
        assert_eq!(repository("https://www.github.com/a/b.git").as_deref(), Some("https://github.com/a/b"));
        assert_eq!(repository("http://codeberg.org/a/b/releases?q=1").as_deref(), Some("https://codeberg.org/a/b"));
        assert_eq!(repository("https://gitea.com/a/b/").as_deref(), Some("https://gitea.com/a/b"));
        assert_eq!(repository("https://example.com/x/y"), None);
        assert_eq!(repository("https://github.com.example.com/x/y"), None, "only the site itself");
        assert_eq!(repository("https://codeberg.org/just-an-owner"), None);
        assert_eq!(source_title("https://codeberg.org/a/b"), "a/b");
        let api = |url| match Source::of_url(url, None).unwrap().kind {
            SourceKind::Repository { forge, api, .. } => (forge, api),
            kind => panic!("{kind:?}"),
        };
        assert_eq!(api("https://github.com/a/b"), (Forge::GitHub, "https://api.github.com/repos/a/b".into()));
        assert_eq!(api("https://codeberg.org/a/b"), (Forge::Codeberg, "https://codeberg.org/api/v1/repos/a/b".into()));
        assert_eq!(api("https://gitea.com/a/b"), (Forge::Gitea, "https://gitea.com/api/v1/repos/a/b".into()));
    }

    /// Codeberg's answer (Forgejo's, as Gitea's) has no checksums: its
    /// file's id tells.
    #[test]
    fn a_codeberg_release_is_read_as_githubs_is() {
        let answer: serde_json::Value = serde_json::from_str(
            r#"{"id":13788204,"tag_name":"v17.0.2","html_url":"https://codeberg.org/a/b/releases/tag/v17.0.2",
                "draft":false,"prerelease":false,"published_at":"2026-11-18T19:33:02+01:00",
                "assets":[{"id":2251269,"name":"App-17.0.2-x86_64.AppImage","size":122786344,
                           "browser_download_url":"https://codeberg.org/a/b/releases/download/v17.0.2/App-17.0.2-x86_64.AppImage",
                           "type":"attachment"}]}"#,
        )
        .unwrap();
        let release = pick(&answer, Some("App-*-x86_64.AppImage")).unwrap();
        assert_eq!((release.version.as_str(), release.asset_id, release.size), ("17.0.2", Some(2251269), 122786344));
        assert_eq!(release.page.as_deref(), Some("https://codeberg.org/a/b/releases/tag/v17.0.2"));
        assert_eq!((release.sha256, release.sha512, release.sha1), (None, None, None));
    }

    /// An app with these versions: `(name, sha256, asset id)`.
    #[test]
    fn with_pre_releases_the_newest_release_with_a_file_counts() {
        let release = |tag: &str, pre: bool, draft: bool, file: &str| {
            serde_json::json!({
                "tag_name": tag, "prerelease": pre, "draft": draft, "published_at": "2026-12-01T00:00:00Z",
                "assets": [{ "id": 1, "name": file, "browser_download_url": format!("https://example.org/{file}"), "size": 10 }],
            })
        };
        let pattern = Some("App-*-x86_64.AppImage");
        // Newest first, as GitHub lists them.
        let releases = [
            release("v3.0-draft", false, true, "App-3.0-x86_64.AppImage"),
            release("v2.1-beta2", true, false, "App-2.1-beta2-aarch64.AppImage"),
            release("v2.1-beta1", true, false, "App-2.1-beta1-x86_64.AppImage"),
            release("v2.0", false, false, "App-2.0-x86_64.AppImage"),
        ];
        let found = newest_with_file(Forge::GitHub, &releases, pattern).unwrap();
        assert_eq!((found.version.as_str(), found.file_name.as_str()), ("2.1-beta1", "App-2.1-beta1-x86_64.AppImage"), "not a draft, and with its file");
        assert!(newest_with_file(Forge::GitHub, &releases[1..2], pattern).unwrap_err().contains("2.1-beta2"), "why the newest has none");
        assert!(newest_with_file(Forge::GitHub, &[], pattern).unwrap_err().contains("no published release"));

        // Only GitHub's count: it's the only source with pre-releases.
        let mut app = sample(&[("1.0", None, None)]);
        app.source_url = Some("https://github.com/owner/app".into());
        app.pre_releases = true;
        assert!(matches!(Source::of(&app).unwrap().kind, SourceKind::Repository { pre_releases: true, .. }));
        app.pre_releases = false;
        assert!(matches!(Source::of(&app).unwrap().kind, SourceKind::Repository { pre_releases: false, .. }));
        let feed = Source::of_url("https://example.com/latest-linux.yml", None).unwrap().with_pre_releases(true);
        assert!(matches!(feed.kind, SourceKind::Feed(_)));
    }

    fn sample(versions: &[(&str, Option<&str>, Option<u64>)]) -> App {
        serde_json::from_value(serde_json::json!({
            "name": "App",
            "type": "appImage",
            "versions": versions.iter().map(|(name, sha256, asset_id)| serde_json::json!({
                "versionName": name, "fileName": format!("App-{name}.AppImage"), "size": 1, "added": "",
                "sha256": sha256, "assetId": asset_id,
            })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn release(tag: &str, sha256: Option<&str>, asset_id: u64) -> Release {
        let mut json = serde_json::json!({
            "tag_name": tag,
            "published_at": "2026-11-06T00:48:33Z",
            "assets": [
                { "id": 1, "name": "App-aarch64.AppImage", "browser_download_url": "https://example.org/a", "size": 10 },
                { "id": asset_id, "name": "App-x86_64.AppImage", "browser_download_url": "https://example.org/x", "size": 10 },
            ],
        });
        if let Some(sha256) = sha256 {
            json["assets"][1]["digest"] = format!("sha256:{sha256}").into();
        }
        pick(&json, Some("App-*x86_64.AppImage")).unwrap()
    }

    #[test]
    fn patterns() {
        assert!(matches("App-*-x86_64.AppImage", "App-2.0-x86_64.AppImage"));
        assert!(matches("App-*-x86_64.AppImage", "app-2.0-x86_64.appimage"));
        assert!(!matches("App-*-x86_64.AppImage", "App-2.0-aarch64.AppImage"));
        assert!(matches("App-v?.AppImage", "App-v3.AppImage"));
        assert!(matches("qdrant-x86_64.AppImage", "qdrant-x86_64.AppImage"));
        assert!(!matches("qdrant-x86_64.AppImage", "qdrant-x86_64.AppImage.zsync"));
    }

    #[test]
    fn reads_the_release() {
        let r = release("v3.0", Some("ABC"), 7);
        assert_eq!((r.version.as_str(), r.file_name.as_str(), r.asset_id), ("3.0", "App-x86_64.AppImage", Some(7)));
        assert_eq!(r.sha256.as_deref(), Some("abc"));
        assert_eq!(release("v3.0", None, 7).sha256, None);
        let json = serde_json::json!({ "tag_name": "v4.0", "assets": [] });
        assert!(pick(&json, Some("Other-*")).unwrap_err().contains("no file named like"));
    }

    #[test]
    fn without_a_pattern_its_the_appimage_for_this_computer() {
        let release = |names: &[&str]| {
            let assets: Vec<serde_json::Value> = names
                .iter()
                .enumerate()
                .map(|(id, name)| serde_json::json!({ "id": id, "name": name, "browser_download_url": "https://example.org/f" }))
                .collect();
            serde_json::json!({ "tag_name": "v1.0", "assets": assets })
        };
        let picked = |names: &[&str]| pick(&release(names), None).map(|r| r.file_name);
        assert_eq!(picked(&["App.AppImage", "App.tar.gz", "SHA256SUMS"]).unwrap(), "App.AppImage", "the only one");
        if std::env::consts::ARCH == "x86_64" {
            assert_eq!(picked(&["App-arm64.AppImage", "App-amd64.AppImage"]).unwrap(), "App-amd64.AppImage", "this computer's");
        }
        assert!(picked(&["App.tar.gz"]).unwrap_err().contains("no AppImage"));
        assert!(picked(&["App-a.AppImage", "App-b.AppImage"]).unwrap_err().contains("several"));
    }

    #[test]
    fn same_file_is_up_to_date_whatever_its_name() {
        // A dropped file, named by date, that's the same file as release 11.0.
        let app = sample(&[("unversioned-2026-11-10-223055", Some("aaa"), None)]);
        assert_eq!(decide(release("11.0", Some("aaa"), 5), &app), Found::UpToDate("unversioned-2026-11-10-223055".into()));
        assert!(matches!(decide(release("11.0", Some("bbb"), 5), &app), Found::Newer(_)));
        // Without GitHub's SHA-256, the release file's id tells.
        let app = sample(&[("11.0", None, Some(5))]);
        assert_eq!(decide(release("v11.0", None, 5), &app), Found::UpToDate("11.0".into()));
    }

    #[test]
    fn a_rebuilt_rolling_release_is_new() {
        let app = sample(&[("continuous", Some("aaa"), Some(5))]);
        assert_eq!(decide(release("continuous", Some("aaa"), 5), &app), Found::UpToDate("continuous".into()));
        let rebuilt = release("continuous", Some("bbb"), 6);
        assert_eq!(decide(rebuilt.clone(), &app), Found::Newer(rebuilt.clone()));
        // The name "continuous" is taken, so it goes in under when it was published.
        assert_eq!(version_name(&rebuilt, &app), "continuous-2026-11-06-004833");
        assert_eq!(version_name(&release("12.0", None, 6), &app), "12.0");
    }

    #[test]
    fn versions_guard_against_downgrades_and_other_builds() {
        let app = sample(&[("2.0", Some("aaa"), None), ("2.1-rc1", None, None)]);
        // Older than an installed pre-release, or another build of 2.0.
        assert_eq!(decide(release("2.0", Some("bbb"), 5), &app), Found::UpToDate("2.1-rc1".into()));
        assert!(matches!(decide(release("2.1", Some("ccc"), 5), &app), Found::Newer(_)));
    }

    /// ComfyUI's, as published.
    const COMFYUI_FEED: &str = "version: 1.2.3
files:
  - url: comfyui-desktop-2-1.2.3-build-261201obhz5ydeo-x86_64.AppImage
    sha512: g47Xcse1KsZdu7Xg47Iwp/bskxuoS3fQkkoVPsJb+ju+qHYDBqZjg5SMOzeNpNxJ+v7JEJy02do0WClrti2/8Q==
    size: 250703060
    blockMapSize: 253160
  - url: comfyui-desktop-2-1.2.3-build-261201obhz5ydeo-amd64.deb
    sha512: N1W99+CibD+hY+nVD5ve2zKoRCjqto1b8uZ/p3ao3Fmqq3mboiC9vysVTEyhx3hk5vKmU5gOZMyeLLug996meQ==
    size: 164029774
path: comfyui-desktop-2-1.2.3-build-261201obhz5ydeo-x86_64.AppImage
sha512: g47Xcse1KsZdu7Xg47Iwp/bskxuoS3fQkkoVPsJb+ju+qHYDBqZjg5SMOzeNpNxJ+v7JEJy02do0WClrti2/8Q==
releaseDate: '2026-12-01T02:07:49.803Z'
";
    const COMFYUI_SHA512: &str = "838ed772c7b52ac65dbbb5e0e3b230a7f6ec931ba84b77d0924a153ec25bfa3bbea8760306a66383948c3b378da4dc49fafec9109cb4d9da3458296bb62dbff1";

    #[test]
    fn a_feed_says_its_latest_file() {
        let url = "https://download.todesktop.com/241130tqe9q3y/latest-linux.yml";
        let release = Feed::parse(COMFYUI_FEED).unwrap().release(url, None).unwrap();
        assert_eq!(release.version, "1.2.3");
        assert_eq!(release.file_name, "comfyui-desktop-2-1.2.3-build-261201obhz5ydeo-x86_64.AppImage", "its AppImage, not its .deb");
        assert_eq!(release.url, "https://download.todesktop.com/241130tqe9q3y/comfyui-desktop-2-1.2.3-build-261201obhz5ydeo-x86_64.AppImage");
        assert_eq!((release.size, release.sha512.as_deref(), release.sha256, release.asset_id), (250703060, Some(COMFYUI_SHA512), None, None));
        assert_eq!(release.published, "2026-12-01T02:07:49.803Z", "without its quotes");
        // A pattern picks another of its files.
        let deb = Feed::parse(COMFYUI_FEED).unwrap().release(url, Some("*.deb")).unwrap();
        assert_eq!(deb.size, 164029774);
        assert!(Feed::parse(COMFYUI_FEED).unwrap().release(url, Some("*.rpm")).unwrap_err().contains("no file named like"));
    }

    #[test]
    fn older_and_odder_feeds() {
        let base = "https://example.com/app/latest-linux.yml";
        // Its one file, the old way, and a SHA-256 (`sha2`).
        let old = Feed::parse("version: v2.0.0\npath: App-2.0.0.AppImage\nsha2: ABC123\n").unwrap().release(base, None).unwrap();
        assert_eq!((old.version.as_str(), old.url.as_str(), old.sha256.as_deref()), ("2.0.0", "https://example.com/app/App-2.0.0.AppImage", Some("abc123")));
        // Files elsewhere, by an address of their own, or from the server's root.
        let elsewhere = "version: \"3.0\"\nfiles:\n  - url: https://cdn.example.org/App%203.0.AppImage?x=1\n";
        let release = Feed::parse(elsewhere).unwrap().release(base, None).unwrap();
        assert_eq!((release.url.as_str(), release.file_name.as_str()), ("https://cdn.example.org/App%203.0.AppImage?x=1", "App 3.0.AppImage"));
        let rooted = Feed::parse("version: 3.0\nfiles:\n  - url: /dl/App.AppImage\n").unwrap().release(base, None).unwrap();
        assert_eq!(rooted.url, "https://example.com/dl/App.AppImage");
        // What can't be used says why.
        assert!(Feed::parse("files:\n  - url: App.AppImage\n").unwrap_err().contains("latest version"));
        assert!(Feed::parse("version: 1.0\nfiles:\n  - url: App.tar.gz\n").unwrap().release(base, None).unwrap_err().contains("no AppImage"));
        let bad = "version: 1.0\nfiles:\n  - url: App.AppImage\n    sha512: not-base64\n";
        assert!(Feed::parse(bad).unwrap().release(base, None).unwrap_err().contains("SHA-512"));
        let escape = "version: 1.0\nfiles:\n  - url: evil%2F..%2F..%2Fx.AppImage\n";
        assert!(Feed::parse(escape).unwrap().release(base, None).unwrap_err().contains("unusable name"));
    }

    #[test]
    fn feeds_are_told_by_their_address() {
        assert!(is_feed("https://download.todesktop.com/241130tqe9q3y/latest-linux.yml"));
        assert!(is_feed("https://example.com/beta-linux-arm64.YAML?token=1"));
        assert!(!is_feed("http://example.com/latest-linux.yml"), "only over https");
        assert!(!is_feed("https://github.com/someone/app"));
        assert!(!is_feed("/home/sam/latest-linux.yml"), "a web address");
        assert!(!is_feed("https://example.com/App.AppImage"));

        let feed = "https://download.todesktop.com/241130tqe9q3y/latest-linux.yml";
        assert_eq!(source_address(&format!(" {feed} ")).as_deref(), Some(feed));
        assert_eq!(source_address("https://github.com/a/b/releases").as_deref(), Some("https://github.com/a/b"));
        assert_eq!(source_address("http://example.com/latest-linux.yml"), None);
        assert_eq!(source_title(feed), "download.todesktop.com");
        assert_eq!(source_title("https://github.com/a/b"), "a/b");
    }

    #[test]
    fn a_zsync_files_header_says_where_its_file_is() {
        let header = "zsync: 0.6.2\nFilename: LibreWolf.x86_64.AppImage\nMTime: Tue, 01 Dec 2026 10:00:00 +0000\nBlocksize: 2048\nLength: 104857600\nHash-Lengths: 2,2,5\nURL: LibreWolf.x86_64.AppImage\nSHA-1: 2FD4E1C67A2D28FCED849EE1BB76E7391B93EB12";
        let url = "https://gitlab.com/api/v4/projects/24386000/packages/generic/librewolf/latest/LibreWolf.x86_64.AppImage.zsync";
        let release = Zsync::parse(header).unwrap().release(url).unwrap();
        assert_eq!(release.version, "", "it doesn't say: the file does");
        assert_eq!(release.version_or("An update"), "An update");
        assert_eq!(release.file_name, "LibreWolf.x86_64.AppImage");
        assert_eq!(release.url, "https://gitlab.com/api/v4/projects/24386000/packages/generic/librewolf/latest/LibreWolf.x86_64.AppImage", "beside it");
        assert_eq!((release.size, release.sha1.as_deref()), (104857600, Some("2fd4e1c67a2d28fced849ee1bb76e7391b93eb12")));
        assert_eq!(release.published, "2026-12-01T10:00:00Z");

        // Its file elsewhere, or not named: from its address, else beside it.
        let elsewhere = Zsync::parse("zsync: 0.6.2\nURL: https://cdn.example.com/v2/App%20Two.AppImage\nSHA-1: 2fd4e1c67a2d28fced849ee1bb76e7391b93eb12").unwrap();
        let release = elsewhere.release("https://example.com/App.AppImage.zsync").unwrap();
        assert_eq!((release.url.as_str(), release.file_name.as_str()), ("https://cdn.example.com/v2/App%20Two.AppImage", "App Two.AppImage"));
        let bare = Zsync::parse("zsync: 0.6.2\nSHA-1: 2fd4e1c67a2d28fced849ee1bb76e7391b93eb12").unwrap();
        assert_eq!(bare.release("https://example.com/dl/App.AppImage.zsync?x=1").unwrap().url, "https://example.com/dl/App.AppImage");

        // What can't be used says why.
        assert!(Zsync::parse("SHA-1: 2fd4e1c67a2d28fced849ee1bb76e7391b93eb12").unwrap_err().contains("isn't a zsync file"));
        assert!(Zsync::parse("zsync: 0.6.2\nSHA-1: nope").unwrap_err().contains("SHA-1"));
        let escaping = Zsync::parse("zsync: 0.6.2\nFilename: ../../.bashrc\nSHA-1: 2fd4e1c67a2d28fced849ee1bb76e7391b93eb12").unwrap();
        assert!(escaping.release("https://example.com/App.AppImage.zsync").unwrap_err().contains("unusable file name"));
    }

    #[test]
    fn zsync_files_are_told_by_their_address() {
        let url = "https://example.com/App-x86_64.AppImage.zsync";
        assert!(is_zsync(url) && is_zsync("https://example.com/App.AppImage.ZSYNC?token=1"));
        assert!(!is_zsync("http://example.com/App.AppImage.zsync"), "only over https");
        assert!(!is_zsync("https://example.com/App.AppImage"));
        assert_eq!(source_address(&format!(" {url}")).as_deref(), Some(url));
        assert!(names_its_file(url) && names_its_file("https://example.com/latest-linux.yml") && !names_its_file("https://github.com/a/b"));
        assert_eq!(source_title(url), "example.com");
    }

    #[test]
    fn a_feeds_sha512_tells_the_same_file() {
        let feed = Feed::parse(COMFYUI_FEED).unwrap().release("https://example.com/latest-linux.yml", None).unwrap();
        // Named oddly (a build's ID), but the same file: up to date.
        let mut app = sample(&[("261201obhz5ydeo", None, None)]);
        assert_eq!(needs_hashing(&feed, &app), Some(glib::ChecksumType::Sha512), "its SHA-512's worked out first");
        app.versions[0].sha512 = Some(COMFYUI_SHA512.into());
        assert_eq!(decide(feed.clone(), &app), Found::UpToDate("261201obhz5ydeo".into()));
        // Unpacked, its AppImage is gone: its version tells.
        let mut unpacked = sample(&[("1.2.3", None, None)]);
        unpacked.versions[0].unpacked = true;
        assert_eq!(needs_hashing(&feed, &unpacked), None);
        assert_eq!(decide(feed.clone(), &unpacked), Found::UpToDate("1.2.3".into()));
        unpacked.versions[0].version_name = "1.2.2".into();
        assert!(matches!(decide(feed, &unpacked), Found::Newer(_)));
    }

    #[test]
    fn hashing_is_only_needed_when_github_has_a_hash() {
        let app = sample(&[("1.0", None, None)]);
        assert_eq!(needs_hashing(&release("2.0", Some("aaa"), 5), &app), Some(glib::ChecksumType::Sha256));
        assert_eq!(needs_hashing(&release("2.0", None, 5), &app), None);
        assert_eq!(needs_hashing(&release("2.0", Some("aaa"), 5), &sample(&[("1.0", Some("bbb"), None)])), None);
    }
}
