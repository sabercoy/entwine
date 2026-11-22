//! The commands that take a while (adding, checking for and installing
//! updates, moving), carried out without blocking the window, and the
//! scheduled update the timer runs.

use super::*;
use crate::update_log::{self, Origin};

/// Carry out a command that takes a while. `cwd`: the folder it was typed
/// in, which a file it names is in (this process may be elsewhere).
pub(super) async fn carry_out(store: &ops::Store, command: Command, out: &Out, cwd: Option<PathBuf>) -> glib::ExitCode {
    match command {
        Command::Add { paths, to, name, version, program, source, pattern, move_, copy } => {
            let paths: Vec<PathBuf> = paths.into_iter().map(|path| cwd.as_ref().map_or_else(|| path.clone(), |cwd| cwd.join(&path))).collect();
            let action = match (move_, copy) {
                (true, _) => Some(AddAction::Move),
                (_, true) => Some(AddAction::Copy),
                _ => None,
            };
            let choices = ops::AddChoices { program, name, version, source_url: source, asset_pattern: pattern, action, ..Default::default() };
            out.done(add(store, &paths, to, choices, out).await)
        }
        Command::Check { apps } => check(store, &apps, out).await,
        Command::Move { app, folder, library, anyway } => {
            let app = match find_app(&store.state.borrow(), &app) {
                Ok(app) => app,
                Err(why) => return out.done(Err(why)),
            };
            let to = match (library, folder) {
                (true, _) | (_, None) => store.state.borrow().defaults.library_location.clone(),
                (false, Some(folder)) => absolute(cwd, folder),
            };
            out.done(move_apps(store, Some(&app), &to, anyway, out).await)
        }
        Command::MoveLibrary { folder, anyway } => {
            let to = absolute(cwd, folder);
            let done = move_apps(store, None, &to, anyway, out).await;
            out.done(done)
        }
        Command::Update { scheduled: true, .. } => scheduled_update(store, out).await,
        Command::Update { apps, .. } => update(store, &apps, out).await,
        _ => unreachable!("only commands that take a while"),
    }
}

pub(super) async fn add(store: &ops::Store, paths: &[PathBuf], to: Option<String>, mut choices: ops::AddChoices, out: &Out) -> Result<ops::Done, String> {
    if let Some(app) = to {
        choices.target = Target::VersionOf(find_app(&store.state.borrow(), &app)?);
    }
    let ops::AddPlan { addition, info, plan, items, action } = ops::plan_add(&store.state.borrow(), paths, choices)?;
    let ops::Installed { outcome, done, .. } = ops::install(store, &info, plan, &items, action, out.progress(String::new())).await?;
    if action == AddAction::Move {
        addition.tidy_up();
    }
    match outcome {
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } | Outcome::AlreadyKnown => Ok(done),
        _ => Err(done.message),
    }
}

/// The apps to check for updates: those named, or every one that can be.
pub(super) fn checkable(state: &State, typed: &[String]) -> Result<Vec<String>, String> {
    if typed.is_empty() {
        let names: Vec<String> =
            state.apps.iter().filter(|app| releases::Source::of(app).is_ok()).map(|app| app.name.clone()).collect();
        if names.is_empty() {
            return Err("No app in the library can be checked for updates: only apps released on GitHub can".into());
        }
        return Ok(names);
    }
    typed
        .iter()
        .map(|typed| {
            let name = find_app(state, typed)?;
            match state.app(&name).map(releases::Source::of) {
                Some(Err(why)) => Err(format!("“{name}” can't be checked for updates: {}", lowercase_first(why))),
                _ => Ok(name),
            }
        })
        .collect()
}

pub(super) async fn check(store: &ops::Store, apps: &[String], out: &Out) -> glib::ExitCode {
    let names = match checkable(&store.state.borrow(), apps) {
        Ok(names) => names,
        Err(why) => return out.done(Err(why)),
    };
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        match ops::check_update(store, &name, Origin::CommandLine).await {
            Ok(Found::UpToDate(version)) => out.out(&format!("{name}: up to date ({version} is the latest release)")),
            Ok(Found::Newer(release)) => {
                let state = store.state.borrow();
                let app = state.app(&name);
                let running = app.and_then(|app| app.active()).map(|v| format!(" ({} now)", v.version_name)).unwrap_or_default();
                let blocked = app.and_then(|app| state.update_blocked(app)).map(|why| format!(", but can't be installed: {why}"));
                out.out(&format!("{name}: {} is available{running}{}", release.version, blocked.unwrap_or_default()));
            }
            Err(why) => {
                out.err(&format!("{name}: couldn't check: {why}"));
                status = glib::ExitCode::FAILURE;
            }
        }
    }
    status
}

pub(super) async fn update(store: &ops::Store, apps: &[String], out: &Out) -> glib::ExitCode {
    let names = match checkable(&store.state.borrow(), apps) {
        Ok(names) => names,
        Err(why) => return out.done(Err(why)),
    };
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        let result = ops::update(store, &name, Origin::CommandLine, out.progress(format!("{name}: "))).await;
        if out.done(result.map(|(done, _)| done).map_err(|why| format!("{name}: {why}"))) != glib::ExitCode::SUCCESS {
            status = glib::ExitCode::FAILURE;
        }
    }
    status
}

/// A folder typed on the command line, as a full path: `cwd` is the
/// folder it was typed in. Without `..` and links, so it's the same path
/// the library has, if it's one of its folders.
pub(super) fn absolute(cwd: Option<PathBuf>, folder: PathBuf) -> PathBuf {
    let folder = cwd.map_or_else(|| folder.clone(), |cwd| cwd.join(&folder));
    std::fs::canonicalize(&folder).unwrap_or(folder)
}

/// Move an app (or, with `None`, the library) into `to`, as its window
/// does, but without asking: `anyway` says to move to where programs can't
/// run. Ctrl+C cancels it, if this is the process it was typed into.
pub(super) async fn move_apps(store: &ops::Store, app: Option<&str>, to: &std::path::Path, anyway: bool, out: &Out) -> Result<ops::Done, String> {
    let names: Vec<String> = match app {
        Some(app) => vec![app.to_string()],
        None => {
            let state = store.state.borrow();
            state.apps.iter().filter(|app| app.overrides.library_location.is_none()).map(|app| app.name.clone()).collect()
        }
    };
    let already = match app {
        Some(app) => store.state.borrow().location_of(app) == to,
        None => store.state.borrow().defaults.library_location == to,
    };
    if !already && !names.is_empty() {
        match ops::check_move(store, &names, to) {
            Err(cant) => return Err(cant.why),
            Ok(Some(warning)) if !anyway => return Err(format!("{warning} To move there all the same, add --anyway.")),
            Ok(_) => {}
        }
    }
    let cancel = gio::Cancellable::new();
    let interrupt = (!out.0.is_remote()).then(|| Interrupt::cancels(&cancel));
    let progress = out.progress(String::new());
    let status = |status: ops::MoveStatus| match status {
        ops::MoveStatus::Copying { fraction, step, .. } if step.is_empty() => progress(&format!("Copying… {:.0}%", fraction * 100.0)),
        ops::MoveStatus::Copying { fraction, step, .. } => progress(&format!("Copying {step}… {:.0}%", fraction * 100.0)),
        ops::MoveStatus::Deleting => progress("Deleting the original…"),
    };
    let result = match app {
        Some(app) => ops::move_app(store, app, to, status, &cancel).await.map_err(|failed| failed.message(app)),
        None => ops::move_library(store, to, status, &cancel).await,
    };
    drop(interrupt);
    // A folder that already has apps in it: say so (see `rescan`).
    if app.is_none() && result.is_ok() {
        let scanned = ops::rescan(&mut store.state.borrow_mut(), false);
        if !scanned.unknown.is_empty() {
            out.err(&format!("{} (see entwine rescan)", ops::unknown_message(&scanned.unknown)));
        }
    }
    result
}

/// What the timer runs (see `schedule`): update the apps that are due,
/// saying only what was installed, or what went wrong. Each update
/// installed gets a notification too.
pub(super) async fn scheduled_update(store: &ops::Store, out: &Out) -> glib::ExitCode {
    // Icons gone from apps' folders, fetched again from their `iconUrl`
    // while it's at it. (How that went doesn't count towards the result.)
    let lost = ops::lost_icons(&store.state.borrow());
    for result in ops::restore_icons(lost).await {
        match result {
            Ok(restored) => out.out(&restored),
            Err(why) => out.err(&why),
        }
    }
    let _ = crate::desktop_entry::sync(&store.state.borrow());
    let mut names = Vec::new();
    {
        let state = store.state.borrow();
        for app in &state.apps {
            match ops::due(&state, app) {
                ops::Due::Yes => names.push(app.name.clone()),
                ops::Due::Skip(why) => ops::log_skipped(&app.name, &why),
                ops::Due::No => {}
            }
        }
    }
    let mut status = glib::ExitCode::SUCCESS;
    for name in names {
        match ops::update(store, &name, Origin::Background, |_| {}).await {
            Ok((done, Some(version))) => {
                // Said already, unless a pinned version still runs.
                let body = if done.message.starts_with("Updated") { String::new() } else { done.message.clone() };
                crate::system::notify(&format!("{name} {version} installed"), &body).await;
                if out.done(Ok(done)) != glib::ExitCode::SUCCESS {
                    status = glib::ExitCode::FAILURE;
                }
            }
            Ok((_, None)) => {}
            Err(why) => {
                out.err(&format!("{name}: {why}"));
                // Once, not every hour it goes on failing the same way.
                if update_log::is_new_failure(&name, Origin::Background) {
                    crate::system::notify(&format!("Couldn't update “{name}”"), &why).await;
                }
                status = glib::ExitCode::FAILURE;
            }
        }
    }
    status
}
