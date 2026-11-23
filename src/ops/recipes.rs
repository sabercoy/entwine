//! Adding an app from a recipe: finding and downloading its latest
//! release, before it's added like any file. The window (Recent, then the
//! Add to Library form) and `entwine add` both go through these.

use super::*;
use crate::recipe::Recipe;

/// The app in the library from the recipe's repository, if there is one:
/// then there's nothing to download.
pub fn added_from(state: &State, recipe: &Recipe) -> Option<String> {
    state
        .apps
        .iter()
        .find(|app| app.source_url.as_deref().and_then(releases::github_repo).as_deref() == Some(recipe.source_url.as_str()))
        .map(|app| app.name.clone())
}

/// Download the latest release `recipe` points to, checked against
/// GitHub's checksum, and the icon it says where to find (`iconUrl`).
/// `status` hears how it goes. Returns where the download is, with the
/// release (and what was downloaded's SHA-256) and the icon (or why it
/// couldn't be fetched) kept in `recipe`.
pub async fn fetch_recipe(recipe: &mut Recipe, status: impl Fn(&str)) -> Result<PathBuf, String> {
    let source = releases::Source::of_repo(&recipe.source_url, recipe.asset_pattern.clone());
    let release = releases::latest(&source).await?;
    status(&format!("Downloading {}…", release.file_name));
    let progress = |fraction: f64| status(&format!("Downloading {}… {:.0}%", release.file_name, fraction * 100.0));
    let path = releases::download(&release, progress).await?;
    let sha256 = files::sha256(&path).await.map_err(|e| format!("Couldn't read the download: {e}"))?;
    if release.sha256.as_ref().is_some_and(|expected| *expected != sha256) {
        let _ = std::fs::remove_file(&path);
        return Err("The download was damaged (it doesn't match GitHub's checksum); try again".into());
    }
    if let Some(url) = recipe.icon_url.clone() {
        status("Fetching its icon…");
        recipe.icon = Some(crate::icon_url::fetch(&url).await);
    }
    recipe.release = Some(Release { sha256: Some(sha256), ..release });
    Ok(path)
}
