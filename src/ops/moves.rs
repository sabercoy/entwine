//! Moving apps, or the whole library folder, somewhere else (another
//! drive, say).

use super::*;

/// Why apps can't be moved somewhere: a heading, and why.
#[derive(Debug)]
pub struct CantMove {
    pub heading: &'static str,
    pub why: String,
}

/// Whether the apps named can be moved into `to`. `Ok(Some(..))`: they
/// can, but programs can't run from there, which the user should know
/// before deciding to.
pub fn check_move(store: &Store, names: &[String], to: &Path) -> Result<Option<String>, CantMove> {
    let cant = |why: String| CantMove { heading: "Can't Move There", why };
    move_problem(store, names, to).map_err(cant)?;
    let warning = match files::can_run_programs(to) {
        Err(e) => return Err(cant(format!("Nothing can be saved in {}: {e}", home_relative(to)))),
        Ok(false) => Some(format!(
            "The drive {} is on doesn't allow programs to run from it. That's usual for a drive formatted for \
             Windows (exFAT or NTFS), or one set up with “noexec”. Apps there won't launch.",
            home_relative(to)
        )),
        Ok(true) => None,
    };
    // Room for whatever has to be copied (a move on the same drive needs none).
    let state = store.state.borrow();
    let needed: u64 = names
        .iter()
        .filter_map(|name| state.app_folder(name))
        .filter(|from| !files::same_drive(from, to))
        .map(|from| files::disk_usage(&from))
        .sum();
    if let Some(free) = files::free_space(to)
        && needed > free
    {
        let what = if names.len() == 1 { names[0].clone() } else { format!("The {} apps", names.len()) };
        let why = format!("{what} needs {}, and there's only {} free there.", glib::format_size(needed), glib::format_size(free));
        return Err(CantMove { heading: "Not Enough Room", why });
    }
    Ok(warning)
}

/// What stops the apps named moving to `to`, if anything (besides room,
/// and whether programs can run there: see `check_move`).
fn move_problem(store: &Store, names: &[String], to: &Path) -> Result<(), String> {
    if !to.is_dir() {
        return Err(state::unavailable(to));
    }
    if store.installing.get() > 0 {
        return Err("Something is being added, updated or moved. Try again once it's finished.".into());
    }
    let state = store.state.borrow();
    for name in names {
        if store.running.borrow().contains(name) {
            return Err(format!("“{name}” is running. Quit it first, so nothing changes while it's moved."));
        }
        if let Some(problem) = state.location_problem(name) {
            return Err(format!("“{name}” isn't available: {problem}"));
        }
        let from = state.app_folder(name).ok_or_else(|| format!("The folder name of “{name}” isn't safe to move"))?;
        if to.starts_with(&from) {
            return Err(format!("“{name}” can't be moved into its own folder"));
        }
        if to.join(name).symlink_metadata().is_ok() {
            return Err(format!("There's already a folder named “{name}” in {}", home_relative(to)));
        }
    }
    Ok(())
}

/// How a move is going.
pub enum MoveStatus {
    /// Copying to another drive (a move on the same drive is instant, so
    /// says nothing): `fraction` of the whole move, and of the app being
    /// copied now (`step` says which), `done` of `total` bytes.
    Copying { fraction: f64, step: String, done: u64, total: u64 },
    /// Copied, and now deleting the original: too late to cancel.
    Deleting,
}

/// Why a move didn't happen.
pub enum MoveFailed {
    Cancelled,
    Error(String),
}

impl MoveFailed {
    pub fn message(&self, name: &str) -> String {
        match self {
            MoveFailed::Cancelled => format!("Moving “{name}” was cancelled; it's where it was"),
            MoveFailed::Error(e) => format!("Couldn't move “{name}”: {e}"),
        }
    }
}

/// Move an app's folder into `to` (another drive, say), or back into the
/// library folder. Check it can go there first (`check_move`).
/// `entwine.json` is only changed once it's there, and the original only
/// deleted after that (see `files::Moved`).
pub async fn move_app(store: &Store, name: &str, to: &Path, status: impl Fn(MoveStatus), cancel: &gio::Cancellable) -> Result<Done, MoveFailed> {
    if store.state.borrow().location_of(name) == to {
        return Ok(Done::new(format!("“{name}” is already in {}", home_relative(to))));
    }
    let _installing = Installing::start(&store.installing);
    let mut done = Done::new(format!("Moved “{name}” to {}", home_relative(to)));
    move_one(store, name, to, &status, &|_| String::new(), 0.0, 1.0, cancel, &mut done).await?;
    Ok(done)
}

/// Make `to` the library folder, moving every app in the old one there
/// (not those kept elsewhere). Check they can go there first
/// (`check_move`). Each app is recorded as moved as soon as it's there,
/// so the library is right even if the rest can't follow.
pub async fn move_library(store: &Store, to: &Path, status: impl Fn(MoveStatus), cancel: &gio::Cancellable) -> Result<Done, String> {
    let (old, names) = {
        let state = store.state.borrow();
        let names: Vec<String> =
            state.apps.iter().filter(|app| app.overrides.library_location.is_none()).map(|app| app.name.clone()).collect();
        (state.defaults.library_location.clone(), names)
    };
    if old == to {
        return Ok(Done::new(format!("The library folder is already {}", home_relative(to))));
    }
    let _installing = Installing::start(&store.installing);
    let mut done = Done::new(match names.len() {
        0 => format!("The library folder is now {}", home_relative(to)),
        _ => format!("Moved the library to {}", home_relative(to)),
    });
    // Each app's share of the progress: how much it has to copy.
    let sizes: Vec<f64> = {
        let state = store.state.borrow();
        let size = |name: &String| match state.app_folder(name) {
            Some(from) if !files::same_drive(&from, to) => files::tree_size(&from) as f64,
            _ => 0.0,
        };
        names.iter().map(size).collect()
    };
    let total = sizes.iter().sum::<f64>().max(1.0);
    let mut start = 0.0;
    for (i, name) in names.iter().enumerate() {
        let share = sizes[i] / total;
        let step = |_: f64| format!("{name} ({} of {})", i + 1, names.len());
        if let Err(failed) = move_one(store, name, to, &status, &step, start, share, cancel, &mut done).await {
            let moved = if i == 0 { "No apps were moved".to_string() } else { format!("{i} of {} apps were moved", names.len()) };
            return Err(format!("{}. {moved}; the library folder is still {}", failed.message(name), home_relative(&old)));
        }
        start += share;
    }
    // All there: it's the library folder now, so they're simply in it.
    {
        let mut state = store.state.borrow_mut();
        state.defaults.library_location = to.to_path_buf();
        for app in &mut state.apps {
            if app.overrides.library_location.as_deref() == Some(to) {
                app.overrides.library_location = None;
            }
        }
    }
    // (Only if nothing else is in it.)
    let _ = std::fs::remove_dir(&old);
    Ok(done.saved(&store.state.borrow()))
}

/// Move one app's folder into `to`, and record (and save) that it's there.
/// Its progress goes from `start` to `start + share` of the whole move;
/// `step` says what's being moved.
#[allow(clippy::too_many_arguments)]
async fn move_one(
    store: &Store,
    name: &str,
    to: &Path,
    status: &impl Fn(MoveStatus),
    step: &dyn Fn(f64) -> String,
    start: f64,
    share: f64,
    cancel: &gio::Cancellable,
    done: &mut Done,
) -> Result<(), MoveFailed> {
    let (from, library) = {
        let state = store.state.borrow();
        let from = state.app_folder(name).ok_or_else(|| MoveFailed::Error("Its folder name isn't safe to move".into()))?;
        (from, state.defaults.library_location.clone())
    };
    let record = |done: &mut Done| {
        let mut state = store.state.borrow_mut();
        if let Some(app) = state.app_mut(name) {
            app.overrides.library_location = (to != library).then(|| to.to_path_buf());
        }
        if let Some(problem) = state.save_problem() {
            done.problems.push(problem);
        }
        // Its desktop entries go on starting it, from where it is now.
        done.problems.extend(crate::desktop_entry::moved(&from, &to.join(name)));
        done.problems.extend(crate::desktop_entry::sync(&state).problems);
    };
    // Nothing on disk (its files were deleted by hand, say): just where to look.
    if !from.exists() {
        record(done);
        return Ok(());
    }
    let total = files::tree_size(&from);
    let copying = !files::same_drive(&from, to);
    let report = |fraction: f64| {
        if copying {
            let done = (fraction * total as f64) as u64;
            status(MoveStatus::Copying { fraction: start + share * fraction, step: step(fraction), done, total });
        }
    };
    report(0.0);
    match files::move_folder(&from, &to.join(name), report, cancel).await {
        Ok(files::Moved::Renamed) => record(done),
        Ok(files::Moved::Copied) => {
            record(done);
            status(MoveStatus::Deleting);
            if let Err(e) = files::remove_folder(&from).await {
                done.problems.push(format!("Moved “{name}”, but couldn't delete it from {}: {e}", home_relative(&from)));
            }
        }
        Err(_) if cancel.is_cancelled() => return Err(MoveFailed::Cancelled),
        Err(e) => return Err(MoveFailed::Error(e.to_string())),
    }
    Ok(())
}
