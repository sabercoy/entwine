//! The commands that take a while (adding, checking for and installing
//! updates, moving), carried out without blocking the window, and the
//! scheduled update the timer runs.

use super::*;
use crate::files;
use crate::recipe::Recipe;
use crate::update_log::{self, Origin};

/// Carry out a command that takes a while. `cwd`: the folder it was typed
/// in, which a file it names is in (this process may be elsewhere).
pub(super) async fn carry_out(store: &ops::Store, command: Command, out: &Out, cwd: Option<PathBuf>) -> glib::ExitCode {
    match command {
        Command::Add { paths, to, folder, anyway, name, version, program, source, pattern, move_, copy, unpack, no_unpack } => {
            let paths: Vec<PathBuf> = paths.into_iter().map(|path| cwd.as_ref().map_or_else(|| path.clone(), |cwd| cwd.join(&path))).collect();
            let folder = folder.map(|folder| absolute(cwd, folder));
            let action = match (move_, copy) {
                (true, _) => Some(AddAction::Move),
                (_, true) => Some(AddAction::Copy),
                _ => None,
            };
            let unpack = (unpack || no_unpack).then_some(unpack);
            let choices = ops::AddChoices { program, name, version, source_url: source, asset_pattern: pattern, action, folder, anyway, unpack, ..Default::default() };
            // Recipes, and only recipes: their apps (see `add_recipe`).
            // A recipe among other files is just a file, as in the window.
            let recipes: Vec<_> = paths.iter().map(|path| Recipe::read_file(path)).collect();
            if !recipes.iter().all(Option::is_some) {
                return out.done(add(store, &paths, to, choices, out).await);
            }
            let result = match recipes.into_iter().flatten().collect::<Vec<_>>() {
                _ if paths.len() > 1 => Err("Add recipes one at a time".to_string()),
                _ if to.is_some() => Err("A recipe adds a new app: leave out --to".to_string()),
                _ if choices.source_url.is_some() => Err("A recipe says where its app is released: leave out --source".to_string()),
                _ if choices.action.is_some() => Err("What's downloaded for a recipe is always moved into the library: leave out --move and --copy".to_string()),
                mut one => match one.remove(0) {
                    Ok(recipe) => add_recipe(store, recipe, choices, out).await,
                    Err(problem) => Err(format!("The recipe {} can't be used: {}", paths[0].display(), crate::ops::lower_first(&problem))),
                },
            };
            out.done(result)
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
        // `APP unpack yes` (see `unpacks`): set, then the versions it has unpacked.
        Command::Set { args } => {
            let app = match find_app(&store.state.borrow(), &args[0]) {
                Ok(app) => app,
                Err(why) => return out.done(Err(why)),
            };
            let set = match ops::set(&mut store.state.borrow_mut(), Some(&app), ops::Setting::Unpack(true)) {
                Ok(set) => set,
                Err(why) => return out.done(Err(why)),
            };
            let unpacked = ops::unpack_versions(store, &app, out.progress(String::new())).await;
            out.done(unpacked.map(|mut done| {
                done.message = format!("{}. {}", set.message, done.message);
                done.problems.splice(0..0, set.problems);
                done
            }))
        }
        Command::Install { folder } => {
            let folder = folder.map(|folder| absolute(cwd, folder));
            out.done(ops::install_self(store, folder, out.progress(String::new())).await)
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
    let addition = ops::addition_for(paths, out.progress(String::new())).await?;
    let ops::AddPlan { addition, info, plan, items, action } = ops::plan_addition(&store.state.borrow(), addition, choices)?;
    let installed = ops::install(store, &info, plan, &items, addition.moves_files(action), out.progress(String::new())).await;
    match installed {
        Ok(ops::Installed { outcome: Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. }, done, .. }) => {
            addition.tidy_up(action);
            Ok(done)
        }
        Ok(ops::Installed { outcome: Outcome::AlreadyKnown, done, .. }) => {
            addition.discard();
            Ok(done)
        }
        Ok(ops::Installed { done, .. }) => {
            addition.discard();
            Err(done.message)
        }
        Err(why) => {
            addition.discard();
            Err(why)
        }
    }
}

/// Add a recipe's app: download its latest release (and its icon), then
/// add it as a new app with the recipe's details, `choices` coming first.
/// What it sets that changes how the app runs is said, as the form shows it.
pub(super) async fn add_recipe(store: &ops::Store, mut recipe: Recipe, mut choices: ops::AddChoices, out: &Out) -> Result<ops::Done, String> {
    if let Some(existing) = ops::added_from(&store.state.borrow(), &recipe) {
        return Err(format!("{} wasn't added: it's already in the library, as “{existing}”", recipe.title()));
    }
    // A pattern given picks the release's file, too.
    if let Some(pattern) = &choices.asset_pattern {
        recipe.asset_pattern = Some(pattern.clone());
    }
    let path = ops::fetch_recipe(&mut recipe, out.progress(String::new())).await.map_err(|why| format!("Couldn't add {}: {why}", recipe.title()))?;
    if let Some(Err(why)) = &recipe.icon {
        out.err(&format!("Its icon couldn't be fetched, so it has its file's own: {why}"));
    }
    let review = recipe.to_review();
    // (A file among its own, if it's one: see `ops::plan_addition`.)
    let icon = recipe.icon.clone().and_then(Result::ok);
    choices.recipe = Some(std::rc::Rc::new(recipe));
    choices.action = Some(AddAction::Move);
    let planned = match ops::addition_for(std::slice::from_ref(&path), out.progress(String::new())).await {
        Ok(addition) => ops::plan_addition(&store.state.borrow(), addition, choices),
        Err(why) => Err(why),
    };
    let ops::AddPlan { addition, info, plan, items, action } = match planned {
        Ok(planned) => planned,
        Err(why) => {
            // Nothing will use what was downloaded.
            let _ = std::fs::remove_file(&path);
            return Err(why);
        }
    };
    let name = plan.entry.name.clone();
    let installed = ops::install(store, &info, plan, &items, addition.moves_files(action), out.progress(String::new())).await;
    let mut done = match installed {
        Ok(ops::Installed { outcome: Outcome::NewApp, done, .. }) => {
            addition.tidy_up(action);
            done
        }
        Ok(ops::Installed { done, .. }) => {
            addition.discard();
            return Err(done.message);
        }
        Err(why) => {
            addition.discard();
            return Err(why);
        }
    };
    let from_files = store.state.borrow().app(&name).is_some_and(|app| app.icon_path.is_some());
    if let Some(icon) = icon.filter(|_| !from_files) {
        let folder = store.state.borrow().app_folder(&name);
        if let Some(Err(e)) = folder.map(|folder| files::save_icon(&folder, &icon)) {
            done.problems.push(format!("Couldn't save its icon: {e}"));
        }
        // Its desktop entry shows it too.
        done.problems.extend(crate::desktop_entry::sync(&store.state.borrow()).problems);
    }
    if !review.is_empty() {
        let review: Vec<String> = review.iter().map(|(setting, value)| format!("{setting}: {value}")).collect();
        done.message += &format!("\nFrom the recipe: {}", review.join(" · "));
    }
    Ok(done)
}

/// The apps to check for updates: those named, or every one that can be.
pub(super) fn checkable(state: &State, typed: &[String]) -> Result<Vec<String>, String> {
    if typed.is_empty() {
        let names: Vec<String> =
            state.apps.iter().filter(|app| releases::Source::of(app).is_ok()).map(|app| app.name.clone()).collect();
        if names.is_empty() {
            return Err("No app in the library can be checked for updates: only apps released on GitHub or Codeberg, through an update feed or a zsync file can".into());
        }
        return Ok(names);
    }
    typed
        .iter()
        .map(|typed| {
            let name = find_app(state, typed)?;
            match state.app(&name).map(releases::Source::of) {
                Some(Err(why)) => Err(format!("“{name}” can't be checked for updates: {}", crate::ops::lower_first(why))),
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
                out.out(&format!("{name}: {} is available{running}{}", release.version_or("an update"), blocked.unwrap_or_default()));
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
        let scanned = ops::rescan(&mut store.state.borrow_mut(), false, Origin::CommandLine);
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
    let mut told_of_limit = false;
    for name in names {
        // GitHub's limit, reached while updating the others: the rest
        // released there wait for it, rather than each being refused.
        let wait = store.state.borrow().app(&name).and_then(|app| releases::Source::of(app).ok()).and_then(|source| releases::github_wait(&source));
        if let Some(wait) = wait {
            ops::log_skipped(&name, &wait);
            continue;
        }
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
                let limited = releases::github_limited().is_some();
                // GitHub's limit: said once, for all the apps it holds up.
                if limited && !told_of_limit {
                    told_of_limit = true;
                    crate::system::notify("Some updates are waiting for GitHub", &why).await;
                }
                // Once, not every hour it goes on failing the same way.
                else if !limited && update_log::is_new_failure(&name, Origin::Background) {
                    crate::system::notify(&format!("Couldn't update “{name}”"), &why).await;
                }
                status = glib::ExitCode::FAILURE;
            }
        }
    }
    status
}
