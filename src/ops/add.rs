//! Adding a program to the library: planning it (as the Add to Library
//! form would), why it might be refused, and copying or moving it in.

use super::*;

/// What adding a file or folder should do, where the Add to Library
/// form would ask: anything left `None` is what the form suggests.
#[derive(Debug, Default)]
pub struct AddChoices {
    pub target: Target,
    /// For a folder with several programs: which one is the app's.
    pub program: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub source_url: Option<String>,
    pub asset_pattern: Option<String>,
    /// Where things beside the program (or in its folder) go, by name.
    pub places: Vec<(String, Place)>,
    pub action: Option<AddAction>,
}

/// Adding a file or folder, worked out (see [`plan_add`]), for `install`.
pub struct AddPlan {
    pub addition: Addition,
    pub info: Inspection,
    pub plan: Plan,
    pub items: Vec<Item>,
    pub action: AddAction,
}

/// Work out adding a file or folder to the library, as the Add to Library
/// form does with what it suggests, and `choices` in place of what's typed
/// into it. Nothing changes yet: `Err` says why it can't be added.
pub fn plan_add(state: &State, path: &Path, choices: AddChoices) -> Result<AddPlan, String> {
    let shown = path.display();
    let addition = match Addition::new(path) {
        Ok(Some(addition)) => addition,
        Ok(None) if path.is_dir() => return Err(format!("There's no program in {shown}")),
        Ok(None) => return Err(format!("{shown} isn't a program")),
        Err(e) => return Err(format!("Couldn't read {shown}: {e}")),
    };
    let program = match choices.program {
        Some(program) if addition.programs.contains(&program) => program,
        Some(program) => {
            let programs = addition.programs.join(", ");
            return Err(format!("{shown} has no program “{program}”; it has: {programs}"));
        }
        None => addition.programs[0].clone(),
    };
    let info = addition.program(&program).map_err(|e| format!("Couldn't read {shown}: {e}"))?;

    let mut details = state.details(&info, &choices.target);
    if let Some(name) = choices.name {
        details.name = state::check_folder_name(&name).map_err(|e| format!("Name: {e}"))?;
    }
    if let Some(version) = choices.version {
        details.version = state::check_folder_name(&version).map_err(|e| format!("Version: {e}"))?;
    }
    // Any page of a GitHub repository means the repository.
    if let Some(url) = choices.source_url {
        details.source_url = Some(releases::github_repo(&url).unwrap_or(url));
    }
    if choices.asset_pattern.is_some() {
        details.asset_pattern = choices.asset_pattern;
    }

    let mut places: Vec<Place> = addition.extras.iter().map(|extra| extra.suggested).collect();
    for (name, place) in choices.places {
        let i = addition.extras.iter().position(|extra| extra.name == name).ok_or_else(|| match addition.extras.len() {
            0 => format!("Nothing else comes with {shown}, so there's no “{name}”"),
            _ => format!(
                "There's no “{name}” with {shown}; there's: {}",
                addition.extras.iter().map(|extra| extra.name.as_str()).collect::<Vec<_>>().join(", ")
            ),
        })?;
        places[i] = place;
    }
    let places = addition.places(&program, &places);
    // A new app with files coming along into its data folder will look
    // for them in the folder it's started in.
    if choices.target == Target::NewApp && places.contains(&Place::Data) && details.run_in.is_none_or(|r| r == RunIn::Home) {
        details.run_in = Some(RunIn::Data);
    }

    let plan = state.plan_with(&info, &details, &choices.target).ok_or_else(|| format!("{shown} isn't a program"))?;
    if let Some(why) = refused(&plan.outcome, &plan.entry.name, &plan.version().version_name, Some(Via::CommandLine)) {
        return Err(why);
    }
    let clashes = addition.clashes(&program, &places, &plan.data_folder());
    if !clashes.is_empty() {
        let names = clashes.iter().map(|name| format!("“{name}”")).collect::<Vec<_>>().join(", ");
        return Err(format!("The app's data folder already has {names}: leave it where it is, or move what's in the data folder out of the way first"));
    }
    let items = addition.items(&program, &places, &plan.core_folder(), &plan.data_folder());
    let action = choices.action.unwrap_or(state.add_action);
    Ok(AddPlan { addition, info, plan, items, action })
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
/// `status` hears how it's going. `Err`: the files couldn't be copied or
/// moved. Otherwise the outcome, which may still be that it wasn't added
/// (the library changed while it was being copied).
pub async fn install(store: &Store, info: &Inspection, plan: Plan, items: &[Item], action: AddAction, status: impl Fn(&str)) -> Result<Installed, String> {
    let _installing = Installing::start(&store.installing);
    let name = plan.entry.name.clone();
    let version = plan.version().version_name.clone();
    let verb = match action {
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
    let mut problems = files::install(items, action, program, progress, &gio::Cancellable::new()).await.map_err(|e| format!("{verb} failed: {e}"))?;
    let committed = store.state.borrow_mut().commit_plan(plan);
    let added = matches!(committed.outcome, Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. });

    // Keep each version's icon in its own folder, so switching versions
    // never means re-reading or replacing an icon.
    if added
        && let Some(icon) = &info.meta.icon
        && let Err(e) = files::save_version_icon(&version_folder, &icon.0)
    {
        problems.push(format!("Couldn't save the icon of “{name}” {version}: {e}"));
    }

    let mut done = Done::new(match &committed.outcome {
        Outcome::NewApp => format!("Added “{name}” {version} to library"),
        Outcome::Active => format!("Added version {version} of “{name}”, now the active version"),
        Outcome::NotActive { active } => {
            let pinned = store.state.borrow().app(&name).and_then(|app| app.pinned_version.clone());
            let why = if pinned.as_ref() == Some(active) { "it's pinned" } else { "it's newer" };
            format!("Added version {version} of “{name}” · {active} is still the active version ({why})")
        }
        Outcome::AlreadyKnown => format!("Already in library: “{name}” {version}"),
        // Only if the library changed while it was being copied: then the
        // copy just made has been retired to the Trash again.
        outcome => format!("Not added: {}", refused(outcome, &name, &version, None).unwrap_or_default()),
    });
    done.problems.append(&mut problems);
    // Versions the version limit removed go to the Trash, not straight to deletion.
    let mut trashed = Vec::new();
    for folder in &committed.retired {
        match files::trash(folder) {
            Ok(()) => trashed.push(folder.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            Err(e) => done.problems.push(format!("Couldn't move {} to Trash: {}", folder.display(), e.message())),
        }
    }
    if !trashed.is_empty() {
        done.message += &format!(" · moved {} to Trash", trashed.join(", "));
    }
    let done = done.saved(&store.state.borrow());
    Ok(Installed { outcome: committed.outcome, done, trashed })
}
