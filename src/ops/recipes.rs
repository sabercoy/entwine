//! Adding an app from a recipe: finding and downloading its latest
//! release, before it's added like any file. The window (Recent, then the
//! Add to Library form) and `entwine add` both go through these.

use super::*;
use crate::recipe::Recipe;

/// The app in the library from the recipe's source, if there is one:
/// then there's nothing to download.
pub fn added_from(state: &State, recipe: &Recipe) -> Option<String> {
    state
        .apps
        .iter()
        .find(|app| app.source_url.as_deref().and_then(releases::source_address).as_deref() == Some(recipe.source_url.as_str()))
        .map(|app| app.name.clone())
}

/// Download the latest release `recipe` points to, checked against
/// the checksums published with it, and the icon it says where to find (`iconUrl`).
/// `status` hears how it goes. Returns where the download is, with the
/// release (and what was downloaded's SHA-256) and the icon (or why it
/// couldn't be fetched) kept in `recipe`.
pub async fn fetch_recipe(recipe: &mut Recipe, status: impl Fn(&str)) -> Result<PathBuf, String> {
    let source = releases::Source::of_url(&recipe.source_url, recipe.asset_pattern.clone())
        .ok_or(releases::NOT_A_SOURCE)?
        .with_pre_releases(recipe.pre_releases == Some(true));
    let release = releases::latest(&source).await?;
    status(&format!("Downloading {}…", release.file_name));
    let progress = |fraction: f64| status(&format!("Downloading {}… {:.0}%", release.file_name, fraction * 100.0));
    let path = releases::download(&release, progress).await?;
    status(&format!("Checking {}…", release.file_name));
    let progress = |fraction: f64| status(&format!("Checking {}… {:.0}%", release.file_name, fraction * 100.0));
    let sha256 = match check_download(&release, &path, &progress).await {
        Ok(sha256) => sha256,
        Err(why) => {
            let _ = std::fs::remove_file(&path);
            return Err(why);
        }
    };
    if let Some(url) = recipe.icon_url.clone() {
        status("Fetching its icon…");
        recipe.icon = Some(crate::icon_url::fetch(&url).await);
    }
    recipe.release = Some(Release { sha256: Some(sha256), ..release });
    Ok(path)
}
