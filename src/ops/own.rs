//! Entwine in its own library: installing the running Entwine there, as an
//! app like any other (see `install_self`), so it's in the app launcher
//! with its icon, and keeps itself up to date from its releases; and
//! keeping the update timer and the link in `~/.local/bin` on the
//! installed one as it updates (see `follow_own_program`).

use super::*;

/// Where Entwine's releases are published, for it to update itself from.
/// (`None`, installed it would be an app with no source: not updated.)
pub const SOURCE_URL: Option<&str> = Some("https://github.com/sabercoy/entwine");

/// Entwine's icon, built into it: so it has it wherever it's run from.
pub const ICON: &[u8] = include_bytes!("../../data/dev.sabercoy.Entwine.svg");

/// Entwine's earlier built-in icons, by their SHA-256: an installed
/// Entwine's icon that's still one of these is made `ICON` (see
/// `refresh_own_icon`). When the icon changes, add the one it replaces.
const EARLIER_ICONS: [&str; 3] = [
    // The spiral rose, to 0.4.2.
    "cbabcc66da6cbf0df1afcd9e7db09b1e32adaa24c467360ad23da4d1ff809024",
    // The rose on a lighter violet (#7340DA), 0.4.3.
    "3fbca0c297ed488d29c4ac4ff87d0aa06a5fd84afee71774812e18429d5434c8",
    // The lavender rose (#EBE2FF) on violet (#5B26C8), 0.4.4 to 0.4.8.
    "e4d2656358bedaed78e98370b669d9632a73d42c0d2f9226063f77fd206f25ff",
];

/// Give the installed Entwine this version's icon, if its icon is still an
/// earlier built-in one: it's saved for the app when Entwine installs
/// itself (see `install_self`), and updates (made by the Entwine before
/// them, which only knows its own) keep it. One the user chose is left as
/// it is. Returns whether it changed, so its desktop entry should be
/// brought up to date.
pub fn refresh_own_icon(state: &State) -> bool {
    let Some(folder) = crate::system::own_app(state).and_then(|app| state.app_folder(&app.name)) else { return false };
    let Some(bytes) = files::find_icon(&folder).and_then(|path| std::fs::read(path).ok()) else { return false };
    let sum = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, &bytes).map(|sum| sum.to_string()).unwrap_or_default();
    bytes != ICON && EARLIER_ICONS.contains(&sum.as_str()) && files::save_icon(&folder, ICON).is_ok()
}

/// This Entwine's version, as the library names it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The release file Entwine comes in, for this computer: what
/// `scripts/release.sh` packs (`entwine-0.1.0-x86_64.tar.gz`).
fn asset_pattern() -> String {
    format!("{}-*-{}.tar.gz", crate::APP_NAME, std::env::consts::ARCH)
}

/// What there is to offer, about installing the running Entwine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// It isn't in its library: it can be installed.
    Install,
    /// It is, as the app named this, but this one's a newer version (a
    /// release just downloaded, say): it can be added as a new version.
    NewVersion { app: String },
}

/// Whether the running Entwine can be installed in its library, or added to
/// it as a new version. `None`: it's running from there, or the library
/// already has this version (or a newer one).
pub fn install_offer(state: &State) -> Option<Offer> {
    let Some(app) = crate::system::own_app(state) else { return Some(Offer::Install) };
    let this = crate::system::this_program().ok()?;
    let folder = state.app_folder(&app.name)?;
    // (Paths compared as they really are: the library folder may be a link.)
    if this.starts_with(folder.canonicalize().unwrap_or(folder)) {
        return None;
    }
    let newer = app.versions.iter().all(|v| crate::version::compare(VERSION, &v.version_name) == Some(std::cmp::Ordering::Greater));
    newer.then(|| Offer::NewVersion { app: app.name.clone() })
}

/// Whether to ask, on opening the window, about installing (see
/// `install_offer`): not for a build being worked on, nor for a version
/// that was turned down ("Not Now") before.
pub fn should_offer(state: &State) -> Option<Offer> {
    if cfg!(debug_assertions) || state.install_declined.as_deref() == Some(VERSION) {
        return None;
    }
    install_offer(state)
}

/// "Not Now": don't ask again about this version.
pub fn decline_install(state: &mut State) -> Done {
    state.install_declined = Some(VERSION.to_string());
    Done::new("Entwine won't ask again: Install Entwine… in its menu installs it").saved(state)
}

/// Why `folder` can't be the library folder Entwine's installed in, if it
/// can't (see `install_self`). Only an empty library can be given a new
/// folder this way: moving one with apps in it is Preferences' Move.
pub fn install_folder_problem(state: &State, folder: &Path) -> Option<String> {
    if *folder == state.defaults.library_location {
        return None;
    }
    if state.apps.iter().any(|app| app.overrides.library_location.is_none()) {
        return Some("The library has apps in it already: move it in Preferences instead".into());
    }
    if !folder.is_dir() {
        return Some(state::unavailable(folder));
    }
    match files::can_run_programs(folder) {
        Err(e) => Some(format!("Nothing can be saved in {}: {e}", home_relative(folder))),
        Ok(false) => Some(format!("Programs can't run from {} (its drive doesn't allow it), so Entwine couldn't run from there", home_relative(folder))),
        Ok(true) => None,
    }
}

/// Install the running Entwine in its library, as the app "Entwine" (or as
/// a new version of it: see `install_offer`): its program copied there,
/// with its icon, its app ID (so its window is matched to its launcher
/// entry), and where its releases are. It's in the app launcher, and its
/// update timer and link in `~/.local/bin`, if there are, run it from there
/// (see `follow_own_program`). `folder`: the library folder to use, if
/// it's another (see `install_folder_problem`). `status` hears how it's going.
pub async fn install_self(store: &Store, folder: Option<PathBuf>, status: impl Fn(&str)) -> Result<Done, String> {
    let offer = install_offer(&store.state.borrow()).ok_or("Entwine is installed in its library already, as this version or a newer one")?;
    if let Some(folder) = folder {
        let mut state = store.state.borrow_mut();
        if let Some(problem) = install_folder_problem(&state, &folder) {
            return Err(problem);
        }
        state.defaults.library_location = folder;
    }
    let program = crate::system::this_program()?;
    let (target, name) = match offer {
        Offer::Install => (Target::NewApp, Some(crate::DISPLAY_NAME.to_string())),
        Offer::NewVersion { app } => (Target::VersionOf(app), None),
    };
    let choices = AddChoices {
        target,
        name,
        version: Some(VERSION.to_string()),
        app_id: Some(crate::APP_ID.to_string()),
        source_url: SOURCE_URL.map(String::from),
        asset_pattern: SOURCE_URL.map(|_| asset_pattern()),
        desktop_entry: Some(true),
        action: Some(AddAction::Copy),
        ..Default::default()
    };
    let addition = Addition::new(std::slice::from_ref(&program))?;
    let AddPlan { addition: _, info, plan, items, action } = plan_addition(&store.state.borrow(), addition, choices)?;
    let Installed { outcome, mut done, .. } = install(store, &info, plan, &items, action, status).await?;
    if !matches!(outcome, Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. }) {
        return Err(done.message);
    }
    let state = store.state.borrow();
    // Its icon, for the app rather than this version (as a chosen one is):
    // a program has none of its own, so the versions it updates to from
    // its releases have none, and they show this one.
    if matches!(outcome, Outcome::NewApp)
        && let Some(folder) = state.app_folder(crate::DISPLAY_NAME)
        && let Err(e) = files::save_icon(&folder, ICON)
    {
        done.problems.push(format!("Couldn't save Entwine's icon: {e}"));
    }
    // Updating in the background, if it's to update itself (or was set up).
    let timer = SOURCE_URL.is_some() || crate::schedule::status(&state).set_up;
    done.problems.extend(follow_own_program(&state, timer));
    if matches!(outcome, Outcome::NewApp) {
        done.message = format!(
            "Installed Entwine {VERSION} in {}: it's in the app launcher now, and the copy run from {} can be deleted",
            home_relative(&state.app_folder(crate::DISPLAY_NAME).unwrap_or_default()),
            home_relative(program.parent().unwrap_or(Path::new("/")))
        );
    }
    Ok(done.saved(&state))
}

/// Point the update timer (`timer`: or set it up, if Auto update is on)
/// and the link in `~/.local/bin` (if Add to PATH is on) at the installed
/// Entwine's active version: after installing it, or a new version of it.
/// Returns what went wrong.
pub fn follow_own_program(state: &State, timer: bool) -> Vec<String> {
    let mut problems = Vec::new();
    if timer && let Err(why) = crate::schedule::sync(state) {
        problems.push(format!("Couldn't point updating in the background at the installed Entwine: {why}"));
    }
    if state.add_to_path && let Err(why) = crate::on_path::sync(state) {
        problems.push(format!("Couldn't point the link in ~/.local/bin at the installed Entwine: {why}"));
    }
    problems
}

/// Why removing this folder (an app's, or a version's) would take away the
/// running Entwine, if it would: it can't remove itself while it's running.
pub fn running_from(folder: &Path) -> Option<String> {
    let this = crate::system::this_program().ok()?;
    this.starts_with(folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf())).then(|| {
        "Entwine is running from it, so it can't remove it: quit Entwine, and remove it with another copy of Entwine, or by deleting its folder"
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_icon_isnt_one_of_the_earlier_ones() {
        let sum = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, ICON).unwrap().to_string();
        assert!(!EARLIER_ICONS.contains(&sum.as_str()), "a new icon replaces them");
    }

    #[test]
    fn the_icon_is_built_in_and_the_release_file_is_known() {
        assert!(String::from_utf8_lossy(ICON).contains("<svg"));
        assert_eq!(asset_pattern(), format!("entwine-*-{}.tar.gz", std::env::consts::ARCH));
        assert!(crate::releases::matches(&asset_pattern(), &format!("entwine-0.2.0-{}.tar.gz", std::env::consts::ARCH)));
    }
}
