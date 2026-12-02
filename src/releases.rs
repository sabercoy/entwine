//! Finding and downloading an app's newest version, from its GitHub releases.
//!
//! Only the latest release counts (GitHub's "latest": not a draft or a
//! pre-release). Its file is picked by the app's `assetPattern`, or else by
//! the name of the newest installed file with its version swapped for `*`.
//!
//! Whether that file is new is decided without downloading it: GitHub
//! gives each release file's SHA-256, which is compared with the installed
//! files' (see [`decide`]).

use std::cmp::Ordering;
use std::path::PathBuf;

use glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gio, glib};
use soup::prelude::*;

use crate::state::App;
use crate::version;

/// The latest release's file for an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release's tag, without a leading `v`.
    pub version: String,
    /// When it was published, e.g. `2026-11-06T00:48:33Z`.
    pub published: String,
    /// Its page on GitHub, which says what changed.
    pub page: Option<String>,
    pub file_name: String,
    pub url: String,
    pub size: u64,
    /// GitHub's id for the file: a new upload gets a new one, even under the same tag.
    pub asset_id: u64,
    /// SHA-256 of the file, as lowercase hex. Only for files uploaded since
    /// GitHub started recording it (2025).
    pub sha256: Option<String>,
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
    api_url: String,
    /// Which release file is the app's, e.g. `photocraft-*-x86_64.AppImage`.
    /// `None` (only from a recipe): the release's AppImage (see `pick`).
    pattern: Option<String>,
}

impl Source {
    /// `Err`: why this app's releases can't be checked.
    pub fn of(app: &App) -> Result<Source, &'static str> {
        let url = app.source_url.as_deref().ok_or("It doesn't say where its releases are published")?;
        let repo = crate::releases::github_repo(url).ok_or("Only apps released on GitHub can be checked")?;
        let newest = app.versions.last().ok_or("It has no versions")?;
        // A release is one file; this app's versions are folders of them.
        if newest.file_name.contains('/') {
            return Err("Apps added as a folder can't be updated from releases yet");
        }
        let pattern = app.asset_pattern.clone().unwrap_or_else(|| default_pattern(newest));
        Ok(Source::of_repo(&repo, Some(pattern)))
    }

    /// For a GitHub repository (`https://github.com/owner/repo`), and the
    /// pattern its app's file has, if it's known.
    pub fn of_repo(repo: &str, pattern: Option<String>) -> Source {
        Source { api_url: repo.replacen("https://github.com/", "https://api.github.com/repos/", 1) + "/releases/latest", pattern }
    }
}

/// The release file pattern for an app that has none of its own: its
/// newest version's file name, with `*` for the version
/// (`App-2.0-x86_64.AppImage` -> `App-*-x86_64.AppImage`).
pub fn default_pattern(newest: &crate::state::Version) -> String {
    newest.file_name.replacen(&newest.version_name, "*", 1)
}

/// Any github.com URL inside a repo -> the repo's root URL.
pub fn github_repo(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split(['/', '?', '#']).filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    Some(format!("https://github.com/{owner}/{repo}"))
}

/// Ask GitHub for the latest release's file. Downloads only the release's
/// description, not the file.
pub async fn latest(source: &Source) -> Result<Release, String> {
    let message = soup::Message::new("GET", &source.api_url).map_err(|e| e.to_string())?;
    if let Some(headers) = message.request_headers() {
        headers.append("Accept", "application/vnd.github+json");
    }
    let body = session().send_and_read_future(&message, glib::Priority::DEFAULT).await.map_err(|e| e.to_string())?;
    match message.status().into_glib() {
        200 => {}
        404 => return Err("GitHub has no published release for it".into()),
        // Without signing in, GitHub allows 60 checks an hour.
        403 | 429 => return Err("GitHub's limit on checks was reached; try again in an hour".into()),
        code => return Err(format!("GitHub answered “{code} {}”", message.reason_phrase().unwrap_or_default())),
    }
    let release: serde_json::Value = serde_json::from_slice(&body).map_err(|e| format!("GitHub's answer couldn't be read: {e}"))?;
    pick(&release, source.pattern.as_deref())
}

/// The part of `latest` that reads GitHub's answer.
///
/// The app's file is the one named like `pattern`. Without one, it's the
/// release's AppImage: the only one, or of several, the only one for this
/// computer's processor (named `x86_64`, `amd64`...).
fn pick(release: &serde_json::Value, pattern: Option<&str>) -> Result<Release, String> {
    let tag = release["tag_name"].as_str().ok_or("The latest release has no tag")?;
    let version = crate::inspect::normalize_version(tag);
    let assets = release["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let name = |asset: &serde_json::Value| asset["name"].as_str().unwrap_or_default().to_lowercase();
    let asset = match pattern {
        Some(pattern) => assets
            .iter()
            .find(|asset| matches(pattern, &name(asset)))
            .ok_or_else(|| format!("Release {version} has no file named like {pattern}"))?,
        None => {
            let appimages: Vec<&serde_json::Value> = assets.iter().filter(|asset| name(asset).ends_with(".appimage")).collect();
            let for_here: Vec<&serde_json::Value> =
                appimages.iter().copied().filter(|asset| this_processor().iter().any(|arch| name(asset).contains(arch))).collect();
            match (&appimages[..], &for_here[..]) {
                ([one], _) | (_, [one]) => *one,
                ([], _) => return Err(format!("Release {version} has no AppImage, so the recipe has to say which file is the app (its “assetPattern”)")),
                _ => return Err(format!("Release {version} has several AppImages, so the recipe has to say which (its “assetPattern”)")),
            }
        }
    };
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
        asset_id: asset["id"].as_u64().ok_or("The release file has no id")?,
        sha256: asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_ascii_lowercase),
        version,
    })
}

/// Is the release's file already installed, or older than what is? In order:
///
/// 1. The same file is installed (same SHA-256, or downloaded from the same
///    release file): up to date.
/// 2. The tag is a version, and an installed version is the same or newer:
///    up to date. (No downgrades, and no "update" to another build of the
///    same version, e.g. a file that was dropped in rather than downloaded.)
/// 3. Otherwise it's new. That includes a rebuilt release under the same
///    tag (`continuous`, `nightly`): it's a different file.
///
/// Only compares the SHA-256s of installed files that have one worked out:
/// the caller does that first (see [`needs_hashing`]).
pub fn decide(release: Release, app: &App) -> Found {
    let same_file = app.versions.iter().find(|v| match &release.sha256 {
        Some(sha256) => v.sha256.as_ref() == Some(sha256),
        None => v.asset_id == Some(release.asset_id),
    });
    if let Some(v) = same_file {
        return Found::UpToDate(v.version_name.clone());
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

/// Whether `decide` needs the SHA-256 of any installed file that doesn't
/// have one yet. (Not when GitHub has none for the release's file.)
pub fn needs_hashing(release: &Release, app: &App) -> bool {
    release.sha256.is_some() && app.versions.iter().any(|v| v.sha256.is_none() && !v.missing)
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
        _ => format!("{}-{}", release.version, release.asset_id),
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
    fn github_urls() {
        assert_eq!(github_repo("https://github.com/storytold/photocraft/issues").as_deref(), Some("https://github.com/storytold/photocraft"));
        assert_eq!(github_repo("https://example.com/x/y"), None);
    }

    /// An app with these versions: `(name, sha256, asset id)`.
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
        assert_eq!((r.version.as_str(), r.file_name.as_str(), r.asset_id), ("3.0", "App-x86_64.AppImage", 7));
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

    #[test]
    fn hashing_is_only_needed_when_github_has_a_hash() {
        let app = sample(&[("1.0", None, None)]);
        assert!(needs_hashing(&release("2.0", Some("aaa"), 5), &app));
        assert!(!needs_hashing(&release("2.0", None, 5), &app));
        assert!(!needs_hashing(&release("2.0", Some("aaa"), 5), &sample(&[("1.0", Some("bbb"), None)])));
    }
}
