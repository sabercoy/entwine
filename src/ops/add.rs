//! Adding a program to the library: planning it (as the Add to Library
//! form would), why it might be refused, and copying or moving it in.

use super::*;

/// What adding a file or folder should do, where the Add to Library
/// form would ask: anything left `None` is what the form suggests.
#[derive(Debug, Default)]
pub struct AddChoices {
    pub target: Target,
    /// With several programs: which one is the app's, as a path within the
    /// version's folder.
    pub program: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub source_url: Option<String>,
    pub asset_pattern: Option<String>,
    pub action: Option<AddAction>,
    /// A folder of its own for a new app, instead of the library folder
    /// (see `Overrides::library_location`).
    pub folder: Option<PathBuf>,
    /// Add it to `folder` even if programs can't run from there.
    pub anyway: bool,
    /// Unpack it, or don't (see `Details::unpack`); `None`: as suggested.
    pub unpack: Option<bool>,
    /// Its app ID, in place of what its file says (for Entwine itself: see
    /// `install_self`).
    pub app_id: Option<String>,
    /// Whether a new app is in the app launcher; `None`: as suits it.
    pub desktop_entry: Option<bool>,
    /// The recipe it was downloaded for (see `fetch_recipe`): its details
    /// come before what's suggested, and `choices` before them.
    pub recipe: Option<Rc<crate::recipe::Recipe>>,
}

/// Adding a file or folder, worked out (see [`plan_add`]), for `install`.
pub struct AddPlan {
    pub addition: Addition,
    pub info: Inspection,
    pub plan: Plan,
    pub items: Vec<Item>,
    pub action: AddAction,
}

/// What's given to add, ready to be planned (see `plan_addition`): an
/// archive given on its own is unpacked first, into the downloads folder
/// (cleared when Entwine starts), and added like a folder. `status` hears
/// that it's being unpacked.
pub async fn addition_for(paths: &[PathBuf], status: impl Fn(&str)) -> Result<Addition, String> {
    let archive = match paths {
        [one] if crate::archive::format_of(one).is_some() => one.clone(),
        _ => return Addition::new(paths),
    };
    let name = archive.file_name().unwrap_or_default().to_string_lossy().into_owned();
    status(&format!("Checking {name}…"));
    let checking = |fraction: f64| status(&format!("Checking {name}… {:.0}%", fraction * 100.0));
    let sha256 = files::checksums(&archive, &[glib::ChecksumType::Sha256], &checking).await.map_err(|e| format!("Couldn't read {name}: {e}"))?.remove(0);
    status(&format!("Unpacking {name}…"));
    static UNPACKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = UNPACKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let scratch = releases::downloads().join(format!("unpacked-{}-{n}", std::process::id()));
    // Named like the archive: its name and version are guessed from that.
    let folder = scratch.join(crate::archive::stem(&name));
    let (from, into) = (archive.clone(), folder.clone());
    let progress = |fraction: f64| status(&format!("Unpacking {name}… {:.0}%", fraction * 100.0));
    let unpacked = files::with_progress(move |said| crate::archive::unpack(&from, &into, said), &progress).await;
    if let Err(why) = unpacked.unwrap_or_else(|| Err(format!("Couldn't unpack {name}"))) {
        let _ = std::fs::remove_dir_all(&scratch);
        return Err(why);
    }
    Addition::unpacked(&folder, crate::addition::Unpacked { path: archive, sha256, scratch })
}

/// `plan_addition`, for files (or a folder) that aren't an archive.
#[cfg(test)]
pub fn plan_add(state: &State, paths: &[PathBuf], choices: AddChoices) -> Result<AddPlan, String> {
    plan_addition(state, Addition::new(paths)?, choices)
}

/// Work out adding files (or a folder, or an unpacked archive) to the
/// library, as one app's version, as the Add to Library form does with
/// what it suggests, and `choices` in place of what's typed into it.
/// Nothing changes yet: `Err` says why it can't be added (and what an
/// archive was unpacked into is deleted).
pub fn plan_addition(state: &State, addition: Addition, choices: AddChoices) -> Result<AddPlan, String> {
    let planned = plan_with_choices(state, &addition, choices);
    match planned {
        Ok((info, plan, items, action)) => Ok(AddPlan { addition, info, plan, items, action }),
        Err(why) => {
            addition.discard();
            Err(why)
        }
    }
}

fn plan_with_choices(state: &State, addition: &Addition, choices: AddChoices) -> Result<(Inspection, Plan, Vec<Item>, AddAction), String> {
    let program = match choices.program {
        Some(program) if addition.programs.contains(&program) => program,
        Some(program) => {
            let programs = addition.programs.join(", ");
            return Err(format!("There's no program “{program}” in what's given; there's: {programs}"));
        }
        None => addition.programs[0].clone(),
    };
    let mut info = addition.program(&program).map_err(|e| format!("Couldn't read {program}: {e}"))?;
    if let Some(recipe) = &choices.recipe {
        recipe.apply_to_file(&mut info);
    }

    let mut details = state.details(&info, &choices.target);
    if choices.target == Target::NewApp && addition.needs_its_folder(&program) {
        details.run_in = Some(RunIn::Version);
    }
    if let Some(recipe) = &choices.recipe {
        recipe.apply(&mut details);
    }
    if let Some(unpack) = choices.unpack {
        if unpack && !(info.kind == inspect::Kind::AppImage && addition.can_unpack()) {
            return Err("Only an AppImage added on its own can be unpacked".into());
        }
        details.unpack = unpack;
    }
    details.unpack &= addition.can_unpack();
    if choices.app_id.is_some() {
        details.app_id = choices.app_id;
    }
    if choices.desktop_entry.is_some() {
        details.desktop_entry = choices.desktop_entry;
    }
    if let Some(name) = choices.name {
        details.name = state::check_folder_name(&name).map_err(|e| format!("Name: {e}"))?;
    }
    if let Some(version) = choices.version {
        details.version = state::check_folder_name(&version).map_err(|e| format!("Version: {e}"))?;
    }
    // Any page of a repository means the repository.
    if let Some(url) = choices.source_url {
        details.source_url = Some(releases::source_address(&url).unwrap_or(url));
    }
    if choices.asset_pattern.is_some() {
        details.asset_pattern = choices.asset_pattern;
    }
    details.sha256 = addition.archive.as_ref().map(|archive| archive.sha256.clone());
    // The library folder given as its own is just the library folder.
    let own_folder = choices.folder.filter(|folder| *folder != state.defaults.library_location);
    if let Some(folder) = &own_folder {
        if choices.target != Target::NewApp {
            return Err("A new version goes where its app is: only a new app can be given a folder".into());
        }
        details.overrides.get_or_insert_default().library_location = Some(folder.clone());
    }

    let mut plan = state.plan_with(&info, &details, &choices.target).ok_or_else(|| format!("{program} isn't a program"))?;
    if let Some(why) = refused(&plan.outcome, &plan.entry.name, &plan.version().version_name, Some(Via::CommandLine)) {
        return Err(why);
    }
    if let Some(folder) = &own_folder {
        let shown = home_relative(folder);
        if !folder.is_dir() {
            return Err(state::unavailable(folder));
        }
        match files::can_run_programs(folder) {
            Err(e) => return Err(format!("Nothing can be saved in {shown}: {e}")),
            Ok(false) if !choices.anyway => {
                return Err(format!(
                    "Programs can't run from {shown} (its drive doesn't allow it), so it wouldn't launch. To add it there all the same, add --anyway."
                ));
            }
            Ok(_) => {}
        }
    }
    addition.stamp(&mut plan);
    if let Some(recipe) = &choices.recipe {
        recipe.stamp(&mut plan);
        // A file among its own, where its release has it; else the image
        // fetched for it, remembered so it can be fetched again if it's lost.
        let path = recipe.icon_path.clone().filter(|path| addition.image_files().iter().any(|(found, _)| found == path));
        if path.is_some() {
            plan.entry.icon_path = path;
        } else if matches!(recipe.icon, Some(Ok(_))) {
            plan.entry.icon_url = recipe.icon_url.clone();
        }
    }
    let items = addition.items(&plan.core_folder());
    let action = choices.action.unwrap_or(state.add_action);
    Ok((info, plan, items, action))
}

/// Whether the app named `name` is Entwine itself (see `system::own_app`).
fn name_is_own(state: &State, name: &str) -> bool {
    crate::system::own_app(state).is_some_and(|app| app.name == name)
}

/// Where a refusal's advice is for: what to do differently depends on
/// whether the file was dropped in the window, or named on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Window,
    CommandLine,
}

/// Why adding `name` `version` can't go ahead, for an outcome that stops
/// it, with what to do instead (`via` the window or the command line), if
/// there's anything. `None`: it can go ahead. The one explanation of each
/// refusal, wherever it's shown.
pub fn refused(outcome: &Outcome, name: &str, version: &str, via: Option<Via>) -> Option<String> {
    use Via::{CommandLine, Window};
    let other_app = |app: &str| match via {
        Some(Window) => Some(format!("drop it on the page of “{app}” to add it as a new version of it")),
        Some(CommandLine) => Some(format!("add it as a new version of it with --to \"{app}\"")),
        None => None,
    };
    let new_app = match via {
        Some(Window) => Some("to add it as a new app, drop it on the Library".to_string()),
        Some(CommandLine) => Some("to add it as a new app, leave out --to".to_string()),
        None => None,
    };
    let (reason, advice) = match outcome {
        Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. } => return None,
        // The same version name, or the same file under another.
        Outcome::AlreadyKnown => (format!("“{name}” already has a version {version}, or this same file"), None),
        Outcome::BelongsTo { app } => (format!("“{app}” is already in the library, and this is a version of it"), other_app(app)),
        Outcome::DifferentApp { other: Some(other) } => (format!("This is “{other}”, not “{name}”"), other_app(other)),
        Outcome::DifferentApp { other: None } => {
            (format!("This isn't a version of “{name}”: its app ID or where it's released is different"), new_app)
        }
        Outcome::DifferentType { file, app } => (
            format!("This is {}, but “{name}” is {}, so it isn't a version of it", file.in_sentence(), app.in_sentence()),
            new_app,
        ),
        Outcome::AppGone => (format!("“{name}” is no longer in the library"), None),
        Outcome::AtLimit { limit, pinned } => {
            let why = match pinned {
                Some(pinned) => format!("{pinned} is pinned and is the oldest"),
                None => format!("{version} is older than all of them"),
            };
            let advice = match via {
                Some(Window) => Some("raise its version limit, or remove one of its versions".to_string()),
                Some(CommandLine) => Some(format!(
                    "raise its version limit (entwine set \"{name}\" version-limit …), or remove one of its versions (entwine remove \"{name}\" …)"
                )),
                None => None,
            };
            (format!("“{name}” already has {limit} versions (its limit), and {why}"), advice)
        }
        Outcome::NameTaken => {
            let advice = match via {
                Some(Window) => Some(format!("choose another name, or if it's a new version of “{name}”, drop it on that app's page")),
                Some(CommandLine) => Some(format!("choose another name with --name, or add it as a new version with --to \"{name}\"")),
                None => None,
            };
            (format!("A different app named “{name}” is already in the library"), advice)
        }
    };
    Some(match advice {
        Some(advice) => format!("{reason}: {advice}"),
        None => reason,
    })
}

/// How an install went (see [`install`]).
pub struct Installed {
    pub outcome: Outcome,
    pub done: Done,
    /// The versions moved to the Trash to keep to the version limit.
    pub trashed: Vec<String>,
}

/// Copy or move a planned program (and `items`: everything that goes with
/// it, the program included) into the library, and record it there: the
/// part of adding that's the same for a file added and for an update.
/// A version to be unpacked (see `Version::unpacked`) is unpacked from its
/// AppImage (`info`) instead, which is then kept or deleted as `action`
/// says. `status` hears how it's going. `Err`: the files couldn't be
/// copied or moved. Otherwise the outcome, which may still be that it
/// wasn't added (the library changed while it was being copied).
pub async fn install(store: &Store, info: &Inspection, mut plan: Plan, items: &[Item], action: AddAction, status: impl Fn(&str)) -> Result<Installed, String> {
    let _installing = Installing::start(&store.installing);
    let name = plan.entry.name.clone();
    let version = plan.version().version_name.clone();
    let unpacking = plan.version().unpacked;
    let verb = match action {
        _ if unpacking => "Unpacking",
        AddAction::Copy => "Copying",
        AddAction::Move => "Moving",
    };
    let version_folder = plan.version_folder();
    status(&format!("{verb} to {}…", version_folder.display()));
    let progress = |fraction: f64| status(&format!("{verb}… {:.0}%", fraction * 100.0));
    let program = plan.entry.executable.then_some(plan.destination.as_path());
    // An app's own location that isn't there is never made: that would put
    // it on this computer's drive in place of one that isn't connected.
    let location = plan.location();
    if location != store.state.borrow().defaults.library_location && !location.is_dir() {
        return Err(format!("{verb} failed: {}", state::unavailable(&location)));
    }
    // Its SHA-1 first, while there's an AppImage to read: a zsync file tells
    // its file by it (see `Version::sha1`).
    if unpacking && plan.version().sha1.is_none() {
        status("Reading it…");
        plan.entry.versions[0].sha1 = files::checksum(&info.path, glib::ChecksumType::Sha1).await.ok();
    }
    let mut problems = match unpacking {
        true => unpack_into(&info.path, &plan.core_folder(), program, &progress).await,
        false => files::install(items, action, program, progress, &gio::Cancellable::new()).await.map_err(|e| format!("{verb} failed: {e}")),
    }?;
    let destination = plan.destination.clone();
    let committed = store.state.borrow_mut().commit_plan(plan);
    let added = matches!(committed.outcome, Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. });
    // As its file is now: to tell if the app changes it (see `check_changes`).
    if added
        && let Ok(meta) = std::fs::metadata(&destination)
        && let Some(entry) = store.state.borrow_mut().app_mut(&name).and_then(|app| app.versions.iter_mut().find(|v| v.version_name == version))
        && !entry.unpacked
    {
        entry.modified = Some(std::os::unix::fs::MetadataExt::mtime(&meta));
    }
    // A new version of Entwine itself: the update timer and the link in
    // `~/.local/bin` run it now (see `follow_own_program`).
    if added && name_is_own(&store.state.borrow(), &name) {
        let state = store.state.borrow();
        problems.extend(follow_own_program(&state, crate::schedule::status(&state).set_up));
    }
    // Unpacked, the AppImage itself goes, if it was to be moved.
    if unpacking && added && action == AddAction::Move
        && let Err(e) = std::fs::remove_file(&info.path)
    {
        problems.push(format!("Added, but couldn't remove the original {}: {e}", info.path.display()));
    }

    // Keep each version's icon in its own folder, so switching versions
    // never means re-reading or replacing an icon.
    if added
        && let Some(icon) = &info.meta.icon
        && let Err(e) = files::save_version_icon(&version_folder, &icon.0)
    {
        problems.push(format!("Couldn't save the icon of “{name}” {version}: {e}"));
    }
    // Its icon is one of its files: said if this version hasn't got it.
    if added {
        let state = store.state.borrow();
        let missing = state.app(&name).and_then(|app| app.icon_path.clone()).filter(|path| {
            state.core_folder(&name, &version).and_then(|core| files::file_within(&core, path)).is_none()
        });
        if let Some(path) = missing {
            problems.push(format!("Its icon, {path}, isn't among the files of {version}: that version shows another icon instead"));
        }
    }

    let mut done = Done::new(match &committed.outcome {
        Outcome::NewApp => format!("Added “{name}” {version} to the library"),
        Outcome::Active => format!("Added version {version} of “{name}”, now the active version"),
        Outcome::NotActive { active } => {
            let pinned = store.state.borrow().app(&name).and_then(|app| app.pinned_version.clone());
            let why = if pinned.as_ref() == Some(active) { "it's pinned" } else { "it's newer" };
            format!("Added version {version} of “{name}” · {active} is still the active version ({why})")
        }
        Outcome::AlreadyKnown => format!("Already in the library: “{name}” {version}"),
        // Only if the library changed while it was being copied: then the
        // copy just made has been retired to the Trash again.
        outcome => format!("Not added: {}", refused(outcome, &name, &version, None).unwrap_or_default()),
    });
    done.problems.append(&mut problems);
    // Added, though it's for another processor: said, as it likely won't run.
    if added && let Some(warning) = crate::inspect::processor_warning(info.processor) {
        done.problems.push(format!("“{name}” {version}: {warning}"));
    }
    // Versions the version limit removed go to the Trash, not straight to deletion.
    let mut trashed = Vec::new();
    for folder in &committed.retired {
        match files::trash(folder) {
            Ok(()) => trashed.push(folder.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            Err(e) => done.problems.push(format!("Couldn't move {} to the Trash: {}", folder.display(), e.message())),
        }
    }
    if !trashed.is_empty() {
        done.message += &format!(" · moved {} to the Trash", trashed.join(", "));
    }
    let done = done.saved(&store.state.borrow());
    Ok(Installed { outcome: committed.outcome, done, trashed })
}
