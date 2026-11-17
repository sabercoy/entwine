//! Updating apps from their GitHub releases: checking for a newer one,
//! downloading and installing it, and when a scheduled update is due.

use super::*;

/// Look up an app's latest release on GitHub (its details, not its file),
/// and compare it with what's installed.
pub async fn check_update(store: &Store, name: &str) -> Result<Found, String> {
    let source = {
        let state = store.state.borrow();
        releases::Source::of(state.app(name).ok_or_else(|| not_in_library(name))?)?
    };
    let release = releases::latest(&source).await?;
    // So a scheduled update knows when it's next due.
    {
        let mut state = store.state.borrow_mut();
        if let Some(app) = state.app_mut(name) {
            app.last_checked = Some(state::timestamp_now());
        }
        // (Saved again by the next change, which says if it fails then.)
        if let Some(problem) = state.save_problem() {
            eprintln!("{problem}");
        }
    }
    hash_installed(store, name, &release).await;
    let state = store.state.borrow();
    let app = state.app(name).ok_or("It's no longer in the library")?;
    Ok(releases::decide(release, app))
}

/// Work out (and save) the SHA-256 of installed files that don't have one
/// yet, if comparing them with `release` needs it. Only ever once per
/// file: added files don't get one until the first check.
async fn hash_installed(store: &Store, name: &str, release: &Release) {
    let to_hash: Vec<(String, PathBuf)> = {
        let state = store.state.borrow();
        let Some(app) = state.app(name).filter(|app| releases::needs_hashing(release, app)) else { return };
        app.versions
            .iter()
            .filter(|v| v.sha256.is_none() && !v.missing)
            .filter_map(|v| Some((v.version_name.clone(), state.version_file(name, v)?)))
            .collect()
    };
    for (version, path) in to_hash {
        match files::sha256(&path).await {
            Ok(sha256) => {
                let mut state = store.state.borrow_mut();
                if let Some(v) = state.app_mut(name).and_then(|app| app.versions.iter_mut().find(|v| v.version_name == version)) {
                    v.sha256 = Some(sha256);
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
}

/// Download a release and add it to the library as a new version of its
/// app (moved, not copied: the download is only a temporary file).
/// `status` hears how it's going.
pub async fn install_update(store: &Store, name: &str, release: &Release, status: impl Fn(&str)) -> Result<Updated, String> {
    status("Downloading…");
    let progress = |fraction: f64| status(&format!("Downloading… {:.0}%", fraction * 100.0));
    let path = releases::download(release, progress).await.map_err(|why| format!("Couldn't download {}: {why}", release.version))?;
    let result = install_download(store, name, release, &path, &status).await;
    let _ = std::fs::remove_file(&path); // still there if it wasn't installed
    result
}

async fn install_download(store: &Store, name: &str, release: &Release, path: &Path, status: &impl Fn(&str)) -> Result<Updated, String> {
    status("Checking the download…");
    let sha256 = files::sha256(path).await.map_err(|e| format!("Couldn't read the download: {e}"))?;
    if release.sha256.as_ref().is_some_and(|expected| *expected != sha256) {
        return Err("The download was damaged (it doesn't match GitHub's checksum); try again".into());
    }
    let mut info = inspect::inspect(path).map_err(|e| format!("Couldn't read the download: {e}"))?;
    // Named after the release's tag (not whatever the file says), like
    // every version that came from a release.
    let version = {
        let state = store.state.borrow();
        releases::version_name(release, state.app(name).ok_or("It's no longer in the library")?)
    };
    info.meta.version = Some(version.clone());
    let mut plan = store.state.borrow().plan_update(&info, name).ok_or("The downloaded file isn't a program")?;
    // So later checks know this file without reading it again.
    plan.entry.versions[0].sha256 = Some(sha256);
    plan.entry.versions[0].asset_id = Some(release.asset_id);
    match &plan.outcome {
        Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } | Outcome::BelongsTo { .. } | Outcome::NameTaken => {
            return Err("The downloaded file seems to be a different app".into());
        }
        Outcome::AppGone => return Err("It's no longer in the library".into()),
        Outcome::AlreadyKnown => {
            return Ok(Updated { version: version.clone(), outcome: Outcome::AlreadyKnown, done: Done::new(format!("“{name}” {version} is already in the library")) });
        }
        Outcome::AtLimit { .. } => {
            let state = store.state.borrow();
            let why = state.app(name).and_then(|app| state.update_blocked(app));
            return Err(why.unwrap_or_else(|| "The version limit is reached".into()));
        }
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } => {}
    }
    let items = [Item { from: info.path.clone(), to: plan.destination.clone() }];
    let (outcome, done) = install(store, &info, plan, &items, AddAction::Move, status).await?;
    match outcome {
        Outcome::Active | Outcome::NotActive { .. } => Ok(Updated { version, outcome, done }),
        _ => Err(done.message),
    }
}

/// Whether a scheduled update should check this app now: its Auto
/// update is on, its releases can be checked, a newer version would have
/// room, and it was last checked long enough ago. (A little under an hour
/// or a day: the timer that runs it isn't to the minute.)
pub fn due(state: &State, app: &crate::state::App) -> bool {
    let every = match state.auto_update(app) {
        AutoUpdate::Off => return false,
        AutoUpdate::Hourly => std::time::Duration::from_secs(45 * 60),
        AutoUpdate::Daily => std::time::Duration::from_secs(23 * 60 * 60),
    };
    if releases::Source::of(app).is_err() || state.update_blocked(app).is_some() {
        return false;
    }
    app.last_checked.as_deref().and_then(state::time_since).is_none_or(|since| since >= every)
}

/// Check an app for an update, and install it if there is one. Returns
/// how it went, and the version installed, if one was.
pub async fn update(store: &Store, name: &str, status: impl Fn(&str)) -> Result<(Done, Option<String>), String> {
    status("Checking for its latest release…");
    let release = match check_update(store, name).await? {
        Found::UpToDate(version) => return Ok((Done::new(format!("“{name}” is up to date: {version} is the latest release")), None)),
        Found::Newer(release) => release,
    };
    {
        let state = store.state.borrow();
        if let Some(why) = state.app(name).and_then(|app| state.update_blocked(app)) {
            return Err(format!("{} is available, but can't be installed: {why}", release.version));
        }
    }
    let updated = install_update(store, name, &release, status).await?;
    let mut done = updated.done;
    if let Outcome::Active = updated.outcome {
        done.message = format!("Updated “{name}” to {}", updated.version);
    }
    let installed = matches!(updated.outcome, Outcome::Active | Outcome::NotActive { .. }).then_some(updated.version);
    Ok((done, installed))
}
