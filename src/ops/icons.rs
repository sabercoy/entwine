//! An app's icon from its `iconUrl` (see `App::icon_url`): fetched again
//! when its file is gone, and forgotten once the user chooses another.

use super::*;

/// An app whose icon came from its `iconUrl`, but whose icon file is gone.
pub struct LostIcon {
    pub app: String,
    pub url: String,
    folder: PathBuf,
}

/// The apps whose icon should be fetched again: ones with an `iconUrl`
/// and no icon of their own in their folder. Only where that folder is
/// there: an app on a drive that isn't connected hasn't lost its icon,
/// and a folder made just for an icon would look like the app's to a
/// rescan (see `scan::reconcile`).
pub fn lost_icons(state: &State) -> Vec<LostIcon> {
    state
        .apps
        .iter()
        .filter_map(|app| {
            let url = app.icon_url.clone()?;
            let folder = state.app_folder(&app.name).filter(|folder| folder.is_dir())?;
            files::find_icon(&folder).is_none().then(|| LostIcon { app: app.name.clone(), url, folder })
        })
        .collect()
}

/// Fetch each lost icon again, and save it as its app's own. Says how
/// each went: restored, or why not.
pub async fn restore_icons(lost: Vec<LostIcon>) -> Vec<Result<String, String>> {
    let mut results = Vec::new();
    for LostIcon { app, url, folder } in lost {
        let saved = match crate::icon_url::fetch(&url).await {
            Ok(icon) => files::save_icon(&folder, &icon).map_err(|e| e.to_string()),
            Err(why) => Err(why),
        };
        results.push(match saved {
            Ok(()) => Ok(format!("Restored the icon of “{app}” from {url}")),
            Err(why) => Err(format!("Couldn't restore the icon of “{app}” from {url}: {why}")),
        });
    }
    results
}

/// Forget where an app's icon came from, now that the user has chosen
/// another or gone back to its own: it's no longer restored from there.
/// Returns why that couldn't be saved, if it couldn't.
pub fn forget_icon_url(state: &mut State, name: &str) -> Option<String> {
    let app = state.app_mut(name)?;
    app.icon_url.take()?;
    state.save_problem()
}
