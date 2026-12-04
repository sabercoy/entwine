//! Updating apps from where they're published (their repository's releases, an
//! updater feed, or a zsync file: see `releases`): checking for a newer one,
//! downloading and installing it, and when a scheduled update is due.

use super::*;
use crate::update_log::{self, Entry, Kind, Origin, Stage};

/// Check an app for a newer release, without installing it, and log how
/// it went.
pub async fn check_update(store: &Store, name: &str, origin: Origin) -> Result<Found, String> {
    let from = running_version(store, name);
    let result = look_up(store, name).await;
    update_log::record(match &result {
        Ok(Found::UpToDate(version)) => up_to_date_entry(name, origin, version),
        Ok(Found::Newer(release)) => release_entry(Entry { from, ..Entry::new(name, origin, Kind::Found) }, release),
        Err(why) => failure_entry(Entry::new(name, origin, Kind::Failed), Stage::Check, why),
    });
    result
}

/// Look up an app's latest release (its details, not its file), and
/// compare it with what's installed.
async fn look_up(store: &Store, name: &str) -> Result<Found, String> {
    let source = {
        let state = store.state.borrow();
        releases::Source::of(state.app(name).ok_or_else(|| not_in_library(name))?)?
    };
    let release = releases::latest(&source).await?;
    // So a scheduled update knows when it's next due.
    update_app(store, name, |app| app.last_checked = Some(state::timestamp_now()));
    hash_installed(store, name, &release).await;
    let found = {
        let state = store.state.borrow();
        releases::decide(release, state.app(name).ok_or("It's no longer in the library")?)
    };
    if matches!(found, Found::UpToDate(_)) {
        update_app(store, name, |app| app.retry_update = false);
    }
    Ok(found)
}

/// Change an app's entry and save it. (If that fails, the next change
/// saves it, and says if it fails then.)
fn update_app(store: &Store, name: &str, change: impl FnOnce(&mut state::App)) {
    let mut state = store.state.borrow_mut();
    if let Some(app) = state.app_mut(name) {
        change(app);
    }
    if let Some(problem) = state.save_problem() {
        eprintln!("{problem}");
    }
}

fn running_version(store: &Store, name: &str) -> Option<String> {
    store.state.borrow().app(name)?.active().map(|version| version.version_name.clone())
}

fn up_to_date_entry(name: &str, origin: Origin, version: &str) -> Entry {
    Entry { to: Some(version.to_string()), ..Entry::new(name, origin, Kind::UpToDate) }
}

fn release_entry(entry: Entry, release: &Release) -> Entry {
    Entry {
        // (Not known yet, for a zsync file's: see `install_inspected`.)
        to: Some(release.version.clone()).filter(|version| !version.is_empty()),
        file: Some(release.file_name.clone()),
        size: Some(release.size),
        release_url: release.page.clone(),
        ..entry
    }
}

fn failure_entry(entry: Entry, stage: Stage, why: &str) -> Entry {
    Entry { stage: Some(stage), reason: Some(why.to_string()), ..entry }
}

/// Work out (and save) the checksum `release` has (its SHA-256, a feed's
/// SHA-512, or a zsync file's SHA-1) of installed files that don't have one yet, if comparing
/// them with it needs it (see `releases::needs_hashing`). Only ever once
/// per file: added files don't get one until the first check.
async fn hash_installed(store: &Store, name: &str, release: &Release) {
    use glib::ChecksumType::{Sha256, Sha512};
    let (kind, to_hash): (glib::ChecksumType, Vec<(String, PathBuf)>) = {
        let state = store.state.borrow();
        let Some(app) = state.app(name) else { return };
        let Some(kind) = releases::needs_hashing(release, app) else { return };
        let lacks = |v: &state::Version| match kind {
            Sha256 => v.sha256.is_none(),
            Sha512 => v.sha512.is_none(),
            _ => v.sha1.is_none(),
        };
        let files = app
            .versions
            .iter()
            // (Unpacked, its file is its AppRun, not the AppImage it was.)
            .filter(|v| lacks(v) && !v.missing && !v.unpacked)
            .filter_map(|v| Some((v.version_name.clone(), state.version_file(name, v)?)))
            .collect();
        (kind, files)
    };
    for (version, path) in to_hash {
        match files::checksum(&path, kind).await {
            Ok(checksum) => {
                let mut state = store.state.borrow_mut();
                if let Some(v) = state.app_mut(name).and_then(|app| app.versions.iter_mut().find(|v| v.version_name == version)) {
                    match kind {
                        Sha256 => v.sha256 = Some(checksum),
                        Sha512 => v.sha512 = Some(checksum),
                        _ => v.sha1 = Some(checksum),
                    }
                }
                if let Some(problem) = state.save_problem() {
                    eprintln!("{problem}");
                }
            }
            Err(e) => eprintln!("Couldn't read {}: {e}", path.display()),
        }
    }
}

/// An update installed (see [`install_update`]).
pub struct Updated {
    /// The version it went in under.
    pub version: String,
    /// `Active`, or `NotActive` (the pinned version still runs).
    pub outcome: Outcome,
    pub done: Done,
    /// The version that was running before.
    pub replaced: Option<String>,
    /// The versions moved to the Trash to make room.
    pub trashed: Vec<String>,
}

/// Why installing an update failed, and at which step.
struct Failure {
    stage: Stage,
    why: String,
}

impl Failure {
    fn at(stage: Stage) -> impl Fn(String) -> Failure {
        move |why| Failure { stage, why }
    }
}

/// Download a release and add it to the library as a new version of its
/// app (moved, not copied: the download is only a temporary file), and log
/// how it went. If it fails, a scheduled update tries again at its next
/// run. `status` hears how it's going.
pub async fn install_update(store: &Store, name: &str, release: &Release, origin: Origin, status: impl Fn(&str)) -> Result<Updated, String> {
    let result = download_and_install(store, name, release, &status).await;
    finish_install(store, name, release, origin, result)
}

async fn download_and_install(store: &Store, name: &str, release: &Release, status: &impl Fn(&str)) -> Result<Updated, Failure> {
    status("Downloading…");
    let progress = |fraction: f64| status(&format!("Downloading… {:.0}%", fraction * 100.0));
    let path = releases::download(release, progress)
        .await
        .map_err(|why| Failure { stage: Stage::Download, why: format!("Couldn't download {}: {why}", release.version_or("the update")) })?;
    let result = install_download(store, name, release, &path, status).await;
    let _ = std::fs::remove_file(&path); // still there if it wasn't installed
    result
}

/// `install_update`, for a file that's already here.
#[cfg(test)]
pub(super) async fn install_file(store: &Store, name: &str, release: &Release, origin: Origin, path: &Path) -> Result<Updated, String> {
    let result = install_download(store, name, release, path, &|_: &str| {}).await;
    finish_install(store, name, release, origin, result)
}

/// Log how installing `release` went, and remember whether to try again.
fn finish_install(store: &Store, name: &str, release: &Release, origin: Origin, result: Result<Updated, Failure>) -> Result<Updated, String> {
    update_app(store, name, |app| app.retry_update = result.is_err());
    let entry = |kind| release_entry(Entry { from: None, ..Entry::new(name, origin, kind) }, release);
    match result {
        Ok(updated) => {
            update_log::record(match &updated.outcome {
                Outcome::AlreadyKnown => up_to_date_entry(name, origin, &updated.version),
                outcome => Entry {
                    to: Some(updated.version.clone()),
                    from: updated.replaced.clone(),
                    still_active: match outcome {
                        Outcome::NotActive { active } => Some(active.clone()),
                        _ => None,
                    },
                    trashed: updated.trashed.clone(),
                    ..entry(Kind::Installed)
                },
            });
            Ok(updated)
        }
        Err(Failure { stage, why }) => {
            update_log::record(failure_entry(Entry { from: running_version(store, name), ..entry(Kind::Failed) }, stage, &why));
            Err(why)
        }
    }
}

/// Check a download against the checksums published with its release (a
/// GitHub release's SHA-256, a feed's SHA-512: see `releases::Feed`, a
/// zsync file's SHA-1: see `releases::Zsync`).
/// Returns its SHA-256, or why it can't be used. (All of them from one
/// read of it: `progress` hears how far that's got, 0.0 to 1.0.)
pub(super) async fn check_download(release: &Release, path: &Path, progress: &impl Fn(f64)) -> Result<String, String> {
    use glib::ChecksumType::{Sha1, Sha256, Sha512};
    let published = [(Some(&release.sha256), Sha256), (Some(&release.sha512), Sha512), (Some(&release.sha1), Sha1)];
    // Its SHA-256 always (it's recorded), and the others it has.
    let wanted: Vec<_> = published.iter().filter(|(expected, kind)| *kind == Sha256 || expected.is_some_and(Option::is_some)).collect();
    let kinds: Vec<_> = wanted.iter().map(|(_, kind)| *kind).collect();
    let found = files::checksums(path, &kinds, progress).await.map_err(|e| format!("Couldn't read the download: {e}"))?;
    let damaged = wanted.iter().zip(&found).any(|((expected, _), found)| expected.and_then(Option::as_ref).is_some_and(|expected| expected != found));
    if damaged {
        return Err("The download was damaged (it doesn't match its published checksum); try again".into());
    }
    Ok(found[0].clone())
}

async fn install_download(store: &Store, name: &str, release: &Release, path: &Path, status: &impl Fn(&str)) -> Result<Updated, Failure> {
    let failed = Failure::at(Stage::Install);
    let replaced = running_version(store, name);
    status("Checking the download…");
    let progress = |fraction: f64| status(&format!("Checking the download… {:.0}%", fraction * 100.0));
    let sha256 = check_download(release, path, &progress).await.map_err(Failure::at(Stage::Checksum))?;
    // An archive: unpacked, its files added like a folder's.
    let addition = match crate::archive::format_of(path) {
        Some(_) => Some(addition_for(&[path.to_path_buf()], status).await.map_err(&failed)?),
        None => None,
    };
    let result = install_inspected(store, name, release, path, addition.as_ref(), sha256, replaced, status).await;
    // (The archive itself is the download, which is deleted.)
    if let Some(addition) = &addition {
        addition.discard();
    }
    result
}

/// `install_download`, once the download is checked (`sha256`), and
/// unpacked if it's an archive (`addition`).
#[allow(clippy::too_many_arguments)]
async fn install_inspected(
    store: &Store,
    name: &str,
    release: &Release,
    path: &Path,
    addition: Option<&Addition>,
    sha256: String,
    replaced: Option<String>,
    status: &impl Fn(&str),
) -> Result<Updated, Failure> {
    let failed = Failure::at(Stage::Install);
    let inspected = match addition {
        // The same program as the version that runs, or the only one.
        Some(addition) => {
            let running = store.state.borrow().app(name).and_then(|app| app.active().map(|version| version.file_name.clone()));
            let program = match running {
                Some(program) if addition.programs.contains(&program) => program,
                _ if addition.programs.len() == 1 => addition.programs[0].clone(),
                _ => return Err(failed(format!("It has several programs, and none is where it was before: {}", addition.programs.join(", ")))),
            };
            addition.program(&program)
        }
        None => inspect::inspect(path),
    };
    let mut info = inspected.map_err(|e| failed(format!("Couldn't read the download: {e}")))?;
    {
        let state = store.state.borrow();
        let app = state.app(name).ok_or_else(|| failed("It's no longer in the library".into()))?;
        // Named after the release's tag (not whatever the file says), like
        // every version that came from a release. A zsync file doesn't say,
        // so then it's what the file says (if anything).
        let found = match release.version.is_empty() {
            true => info.meta.version.clone(),
            false => Some(release.version.clone()),
        };
        // A zsync file only says its file's different: one that's older than
        // what's installed isn't an update, and isn't downloaded again.
        if release.version.is_empty()
            && let Some(found) = &found
            && let Some(newer) = app.versions.iter().rev().find(|v| crate::version::compare(found, &v.version_name) == Some(std::cmp::Ordering::Less))
        {
            let newer = newer.version_name.clone();
            drop(state);
            update_app(store, name, |app| app.older_file = release.sha1.clone());
            let done = Done::new(format!("The file at the source of “{name}” is version {found}, older than {newer} in the library: it isn't installed"));
            return Ok(Updated { version: newer, outcome: Outcome::AlreadyKnown, done, replaced, trashed: Vec::new() });
        }
        info.meta.version = found.map(|found| releases::version_name(&Release { version: found, ..release.clone() }, app));
    }
    let mut plan = store.state.borrow().plan_update(&info, name, Some(sha256.clone()), addition.is_none()).ok_or_else(|| failed("The downloaded file isn't a program".into()))?;
    // (Without a version, it's named as an added file is: `unversioned-…`.)
    let version = plan.version().version_name.clone();
    // So later checks know this file without reading it again.
    plan.entry.versions[0].sha256 = Some(sha256);
    plan.entry.versions[0].asset_id = release.asset_id;
    plan.entry.versions[0].sha512 = release.sha512.clone();
    plan.entry.versions[0].sha1 = release.sha1.clone();
    match &plan.outcome {
        Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } | Outcome::BelongsTo { .. } | Outcome::NameTaken => {
            return Err(failed("The downloaded file seems to be a different app".into()));
        }
        Outcome::AppGone => return Err(failed("It's no longer in the library".into())),
        Outcome::AlreadyKnown => {
            let done = Done::new(format!("“{name}” {version} is already in the library"));
            return Ok(Updated { version, outcome: Outcome::AlreadyKnown, done, replaced, trashed: Vec::new() });
        }
        Outcome::AtLimit { .. } => {
            let state = store.state.borrow();
            let why = state.app(name).and_then(|app| state.update_blocked(app));
            return Err(failed(why.unwrap_or_else(|| "The version limit is reached".into())));
        }
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } => {}
    }
    let items = match addition {
        Some(addition) => addition.items(&plan.core_folder()),
        None => vec![Item { from: info.path.clone(), to: plan.destination.clone() }],
    };
    let Installed { outcome, done, trashed } = install(store, &info, plan, &items, AddAction::Move, status).await.map_err(&failed)?;
    match outcome {
        Outcome::Active | Outcome::NotActive { .. } => Ok(Updated { version, outcome, done, replaced, trashed }),
        _ => Err(failed(done.message)),
    }
}

/// What a scheduled update should do about an app now.
#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    /// Nothing: Auto update is off, it has no releases to look at, or it
    /// was checked recently enough.
    No,
    Yes,
    /// It's time, but it can't be done, for this reason.
    Skip(String),
}

/// Whether a scheduled update should check this app now: its Auto update
/// is on, it was last checked long enough ago (or its last install
/// failed), its releases can be checked, and a newer version would have
/// room. (A little under an hour or a day: the timer that runs it isn't to
/// the minute.)
pub fn due(state: &State, app: &state::App) -> Due {
    let every = match state.auto_update(app) {
        AutoUpdate::Off => return Due::No,
        AutoUpdate::Hourly => std::time::Duration::from_secs(45 * 60),
        AutoUpdate::Daily => std::time::Duration::from_secs(23 * 60 * 60),
    };
    let time = app.retry_update || app.last_checked.as_deref().and_then(state::time_since).is_none_or(|since| since >= every);
    if !time {
        return Due::No;
    }
    match releases::Source::of(app) {
        // (Most apps without a source were never meant to have updates.)
        Err(_) if app.source_url.is_none() => return Due::No,
        Err(why) => return Due::Skip(why.to_string()),
        Ok(source) => {
            if let Some(wait) = releases::github_wait(&source) {
                return Due::Skip(wait);
            }
        }
    }
    state.update_blocked(app).map_or(Due::Yes, Due::Skip)
}

/// Log that a scheduled update couldn't try an app (see [`Due::Skip`]).
pub fn log_skipped(name: &str, why: &str) {
    update_log::record(Entry { reason: Some(why.to_string()), ..Entry::new(name, Origin::Background, Kind::Skipped) });
}

/// Check an app for an update, and install it if there is one, logging
/// how it went. Returns that, and the version installed, if one was.
pub async fn update(store: &Store, name: &str, origin: Origin, status: impl Fn(&str)) -> Result<(Done, Option<String>), String> {
    status("Checking for its latest release…");
    let release = match look_up(store, name).await {
        Ok(Found::UpToDate(version)) => {
            update_log::record(up_to_date_entry(name, origin, &version));
            return Ok((Done::new(format!("“{name}” is up to date: {version} is the latest release")), None));
        }
        Ok(Found::Newer(release)) => release,
        Err(why) => {
            update_log::record(failure_entry(Entry::new(name, origin, Kind::Failed), Stage::Check, &why));
            return Err(why);
        }
    };
    let blocked = {
        let state = store.state.borrow();
        state.app(name).and_then(|app| state.update_blocked(app))
    };
    if let Some(why) = blocked {
        let skipped = Entry { reason: Some(why.clone()), ..Entry::new(name, origin, Kind::Skipped) };
        update_log::record(release_entry(skipped, &release));
        return Err(format!("{} is available, but can't be installed: {why}", release.version_or("An update")));
    }
    let updated = install_update(store, name, &release, origin, status).await?;
    let mut done = updated.done;
    if let Outcome::Active = updated.outcome {
        done.message = format!("Updated “{name}” to {}", updated.version);
    }
    let installed = matches!(updated.outcome, Outcome::Active | Outcome::NotActive { .. }).then_some(updated.version);
    Ok((done, installed))
}
