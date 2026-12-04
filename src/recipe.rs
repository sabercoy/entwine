//! Recipes: what an app's publisher (or anyone) can share so others can add
//! it in one step. A recipe is JSON with the app's details, using the same
//! names as `entwine.json`, so an app's entry copied out of that works too:
//!
//! ```json
//! {
//!   "schemaVersion": 1,
//!   "name": "PhotoCraft",
//!   "appId": "ai.storyteller.photocraft",
//!   "sourceUrl": "https://github.com/storytold/photocraft",
//!   "assetPattern": "photocraft-*-x86_64.AppImage",
//!   "homepageUrl": "https://photocraft.example",
//!   "iconUrl": "https://photocraft.example/icon.svg",
//!   "keywords": ["photo", "image", "editor"],
//!   "runIn": "home",
//!   "launchOptions": "--no-telemetry",
//!   "desktopEntry": true
//! }
//! ```
//!
//! Only `sourceUrl` is needed: a GitHub or Codeberg repository, an updater feed
//! (`https://…/latest-linux.yml`, see `releases::Feed`), or a zsync file
//! (`https://….AppImage.zsync`, see `releases::Zsync`): adding from a recipe
//! downloads its latest release (and its `iconUrl`'s icon, see `icon_url`),
//! then opens the Add to Library form filled in from it. Anything only true on one computer (versions, pins, folders)
//! or that's the user's own choice (how often to update, how many versions
//! to keep) is ignored, and isn't exported.

use serde::{Deserialize, Serialize};

use crate::releases::{names_its_file, source_address};
use crate::releases::Release;
use crate::state::{Details, App, RunIn, check_folder_name};

/// The recipe format this Entwine writes, in `schemaVersion`. A recipe
/// saying a later one is refused: it may mean something this one can't do.
const FORMAT: u32 = 1;

/// The most a recipe file is read: recipes are small, and anything bigger
/// is something else.
const MAX_SIZE: u64 = 1 << 20;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Where the app's releases are: its GitHub or Codeberg repository, its updater
    /// feed, or its zsync file (always there in a recipe that's been read).
    #[serde(default)]
    pub source_url: String,
    /// Which release file is the app. Without one, the release's only
    /// AppImage (see `releases::pick`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage_url: Option<String>,
    /// Where to fetch the app's icon from (see `icon_url`), to use instead
    /// of the one its file has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// Its icon is a file among its own (see `App::icon_path`): this one,
    /// as a path within what its release brings (`share/icons/app.svg`).
    /// Each version shows its own. Before `iconUrl`, if both are given:
    /// that's used if the release doesn't have the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// Words it's found by in the app launcher (see `App::keywords`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_in: Option<RunIn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_options: Option<String>,
    /// Whether it's in the app launcher (see `App::desktop_entry`). Without
    /// it, as for any app added: for one that has a window, if that can be
    /// told (a program that only loads its window's libraries once it's
    /// running can't be).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_entry: Option<bool>,
    /// Whether its AppImage is unpacked (see `App::unpack`). Without it,
    /// only if it can't run as it is on the computer it's added on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpack: Option<bool>,
    /// Whether its updates include pre-releases (see `App::pre_releases`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_releases: Option<bool>,
    /// The release downloaded for it (not part of a recipe), with the
    /// SHA-256 of what was downloaded.
    #[serde(skip)]
    pub release: Option<Release>,
    /// The icon fetched from `icon_url` (not part of a recipe), ready to
    /// save, or why it couldn't be.
    #[serde(skip)]
    pub icon: Option<Result<Vec<u8>, String>>,
}

impl Recipe {
    /// Read a recipe from its JSON, or say why it can't be used.
    pub fn parse(text: &str) -> Result<Recipe, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("It isn't valid JSON: {e}"))?;
        if !value.is_object() {
            return Err("It isn't a recipe: a recipe is a JSON object, { … }".into());
        }
        // Each field read on its own, so one of the wrong type says which.
        let mut recipe: Recipe = serde_json::from_value(value).map_err(|e| format!("It isn't a recipe Entwine can read: {e}"))?;
        if recipe.schema_version.is_some_and(|format| format > FORMAT) {
            return Err("It's a recipe for a newer version of Entwine".into());
        }
        if recipe.source_url.trim().is_empty() {
            return Err("It doesn't say where the app's releases are published (its “sourceUrl”)".into());
        }
        recipe.source_url = source_address(&recipe.source_url).ok_or(
            "Its “sourceUrl” isn't a GitHub or Codeberg repository, an update feed (https://…-linux.yml) or a zsync file (https://….zsync): only apps released on one can be added from a recipe",
        )?;
        recipe.icon_url = recipe.icon_url.map(|url| url.trim().to_string()).filter(|url| !url.is_empty());
        recipe.icon_path = recipe.icon_path.map(|path| path.trim().to_string()).filter(|path| !path.is_empty());
        if recipe.icon_path.as_deref().is_some_and(|path| !crate::files::is_inner_path(path)) {
            return Err("Its “iconPath” isn't a path within the app's files (like share/icons/app.svg)".into());
        }
        if let Some(options) = &recipe.launch_options {
            crate::launch::check(options).map_err(|e| format!("Its launch options can't be used: {e}"))?;
        }
        Ok(recipe)
    }

    /// The recipe in a file, if it's one: `None` if it isn't JSON at all
    /// (then it may be a program); `Err` if it's JSON, but not a recipe
    /// that can be used. Any file name will do. An `iconUrl` that's a
    /// relative path is the file's neighbour (see `in_folder`).
    pub fn read_file(path: &std::path::Path) -> Option<Result<Recipe, String>> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_SIZE {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        let folder = path.parent().unwrap_or(std::path::Path::new("/"));
        text.trim_start().starts_with('{').then(|| Recipe::parse(&text).map(|recipe| recipe.in_folder(folder)))
    }

    /// The recipe, read from a file in `folder`: an `iconUrl` that's a path
    /// relative to it, made a full path.
    pub fn in_folder(mut self, folder: &std::path::Path) -> Recipe {
        self.icon_url = self.icon_url.map(|url| crate::icon_url::relative_to(&url, folder));
        self
    }

    /// The recipe for an app in the library, to share: what anyone adding
    /// it needs, and nothing that's only true on this computer. `None`
    /// without a source updates come from (there'd be nothing to download).
    pub fn of(app: &App) -> Option<Recipe> {
        let source_url = source_address(app.source_url.as_deref()?)?;
        // The pattern updates use: the app's own, else its newest file's name
        // with the version as `*` (not for a feed or a zsync file, which
        // says which file).
        let asset_pattern = app.asset_pattern.clone().or_else(|| {
            if names_its_file(&source_url) {
                return None;
            }
            let newest = app.versions.last()?;
            let pattern = newest.file_name.replacen(&newest.version_name, "*", 1);
            (pattern.contains('*') && !pattern.contains('/')).then_some(pattern)
        });
        Some(Recipe {
            schema_version: Some(FORMAT),
            name: Some(app.name.clone()),
            app_id: app.app_id.clone(),
            source_url,
            asset_pattern,
            homepage_url: app.homepage_url.clone(),
            icon_url: app.icon_url.clone(),
            icon_path: app.icon_path.clone(),
            keywords: app.keywords.clone(),
            run_in: Some(app.run_in),
            launch_options: Some(app.launch_options.clone()).filter(|options| !options.is_empty()),
            // Only for one that may not be told to have a window: an
            // AppImage starts with it on anyway. (And not off: an app added
            // before Entwine made desktop entries has it off.)
            desktop_entry: (app.desktop_entry && app.kind != crate::state::AppType::AppImage).then_some(true),
            // (Only on: off, it's unpacked anyway where it can't run as it is.)
            unpack: app.unpack.then_some(true),
            pre_releases: app.pre_releases.then_some(true),
            release: None,
            icon: None,
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }

    /// What to call it before anything's downloaded: its name, else its
    /// source's (`owner/repo`, or a feed's site).
    pub fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| crate::releases::source_title(&self.source_url))
    }

    /// The file downloaded for it, as the recipe says: named as it says,
    /// and versioned like its release.
    pub fn apply_to_file(&self, info: &mut crate::inspect::Inspection) {
        info.meta.name = self.name.clone().or(info.meta.name.take());
        // (A zsync file doesn't say: then the file does.)
        info.meta.version = self.release.as_ref().map(|release| release.version.clone()).filter(|version| !version.is_empty()).or(info.meta.version.take());
    }

    /// What adding the file downloaded for it remembers of its release: so
    /// update checks know the file without reading it again (as for updates).
    pub fn stamp(&self, plan: &mut crate::state::Plan) {
        if let Some(release) = &self.release {
            plan.entry.versions[0].sha256 = release.sha256.clone();
            plan.entry.versions[0].asset_id = release.asset_id;
            plan.entry.versions[0].sha512 = release.sha512.clone();
            plan.entry.versions[0].sha1 = release.sha1.clone();
        }
    }

    /// Fill the Add to Library form's details in from the recipe: it knows
    /// the app better than its file does.
    pub fn apply(&self, details: &mut Details) {
        if let Some(name) = self.name.as_deref().and_then(|name| check_folder_name(name).ok()) {
            details.name = name;
        }
        details.app_id = self.app_id.clone().or(details.app_id.take());
        details.source_url = Some(self.source_url.clone());
        details.asset_pattern = self.asset_pattern.clone().or(details.asset_pattern.take());
        details.homepage_url = self.homepage_url.clone().or(details.homepage_url.take());
        if !self.keywords.is_empty() {
            details.keywords = crate::state::merge_keywords([self.keywords.clone()]);
        }
        if self.run_in.is_some() {
            details.run_in = self.run_in;
        }
        if self.launch_options.is_some() {
            details.launch_options = self.launch_options.clone();
        }
        if self.desktop_entry.is_some() {
            details.desktop_entry = self.desktop_entry;
        }
        // (Off, it's still unpacked where it can't run as it is.)
        details.unpack |= self.unpack == Some(true);
        if let Some(on) = self.pre_releases {
            details.pre_releases = on;
        }
    }

    /// What the form should point out before it's added, as (setting,
    /// value): the settings that change how it runs. Empty if it sets none.
    pub fn to_review(&self) -> Vec<(&'static str, String)> {
        let mut review = Vec::new();
        if let Some(options) = self.launch_options.as_deref().filter(|options| !options.trim().is_empty()) {
            review.push(("Launch options", options.to_string()));
        }
        if let Some(run_in) = self.run_in.filter(|run_in| *run_in != RunIn::Home) {
            review.push(("Run in", run_in.label().to_string()));
        }
        // (What's installed: betas and test builds too.)
        if self.pre_releases == Some(true) {
            review.push(("Updates", "Include pre-releases".to_string()));
        }
        review
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_github_source_is_needed() {
        let recipe = Recipe::parse(r#"{ "sourceUrl": "https://github.com/storytold/photocraft/releases" }"#).unwrap();
        assert_eq!(recipe.source_url, "https://github.com/storytold/photocraft", "any page of the repository means it");
        assert_eq!(recipe.title(), "storytold/photocraft");
        assert!(recipe.to_review().is_empty());

        // Or an updater feed's address.
        let feed = "https://download.todesktop.com/241130tqe9q3y/latest-linux.yml";
        let recipe = Recipe::parse(&format!(r#"{{ "sourceUrl": " {feed} " }}"#)).unwrap();
        assert_eq!((recipe.source_url.as_str(), recipe.title().as_str()), (feed, "download.todesktop.com"));
    }

    #[test]
    fn what_cant_be_used_says_why() {
        let problem = |text: &str| Recipe::parse(text).unwrap_err();
        assert!(problem("not json").contains("isn't valid JSON"));
        assert!(problem("[1, 2]").contains("JSON object"));
        assert!(problem(r#"{ "name": "PhotoCraft" }"#).contains("sourceUrl"));
        assert!(problem(r#"{ "sourceUrl": "https://gitlab.com/a/b" }"#).contains("GitHub"));
        assert!(problem(r#"{ "sourceUrl": "http://example.com/latest-linux.yml" }"#).contains("https://"), "a feed only over https");
        assert!(problem(r#"{ "schemaVersion": 2, "sourceUrl": "https://github.com/a/b" }"#).contains("newer version"));
        assert!(problem(r#"{ "sourceUrl": "https://github.com/a/b", "launchOptions": "--name \"oops" }"#).contains("launch options"));
        assert!(problem(r#"{ "sourceUrl": "https://github.com/a/b", "runIn": "somewhere" }"#).contains("somewhere"));
    }

    #[test]
    fn an_entry_from_entwine_json_works_and_only_shareable_parts_count() {
        let entry = r#"{
            "name": "Krokiet", "type": "program", "appId": null, "pinnedVersion": "1.0", "executable": true,
            "versions": [{ "versionName": "1.0", "fileName": "krokiet", "size": 1, "added": "" }],
            "sourceUrl": "https://github.com/qarmin/czkawka", "assetPattern": "linux_krokiet_*", "runIn": "data",
            "overrides": { "libraryLocation": "/mnt/mine", "autoUpdate": "off", "versionLimit": 9 }
        }"#;
        let recipe = Recipe::parse(entry).unwrap();
        assert_eq!(recipe.name.as_deref(), Some("Krokiet"));
        assert_eq!(recipe.asset_pattern.as_deref(), Some("linux_krokiet_*"));
        assert_eq!(recipe.run_in, Some(RunIn::Data));
        assert_eq!(recipe.to_review(), [("Run in", "App's data folder".to_string())]);
        // Written back out, none of the rest is there.
        let json = recipe.to_json();
        for left_out in ["versions", "pinnedVersion", "overrides", "libraryLocation", "executable", "type"] {
            assert!(!json.contains(left_out), "{left_out} isn't shared");
        }
    }

    #[test]
    fn a_library_app_exports_what_others_need() {
        let app: App = serde_json::from_value(serde_json::json!({
            "name": "PhotoCraft", "type": "appImage", "appId": "ai.storyteller.photocraft",
            "sourceUrl": "https://github.com/storytold/photocraft",
            "versions": [{ "versionName": "2.0", "fileName": "photocraft-2.0-x86_64.AppImage", "size": 1, "added": "" }],
            "launchOptions": "%command% --fast", "iconUrl": "https://photocraft.example/icon.svg",
            "overrides": { "libraryLocation": "/mnt/mine", "versionLimit": 9 }
        }))
        .unwrap();
        let recipe = Recipe::of(&app).unwrap();
        assert_eq!(recipe.asset_pattern.as_deref(), Some("photocraft-*-x86_64.AppImage"), "the pattern updates would use");
        assert_eq!(recipe.schema_version, Some(FORMAT));
        assert_eq!(recipe.icon_url.as_deref(), Some("https://photocraft.example/icon.svg"), "so it brings its icon along");
        let json = recipe.to_json();
        assert!(json.contains(r#""schemaVersion": 1"#));
        assert!(!json.contains("/mnt/mine") && !json.contains("versionLimit") && !json.contains("release\""));
        assert_eq!(Recipe::parse(&json).unwrap(), recipe, "and reads back the same");

        assert_eq!(recipe.desktop_entry, None, "an AppImage's starts on anyway");
        assert_eq!(recipe.unpack, None, "nor is it unpacked");
        let unpacked = App { unpack: true, ..app.clone() };
        assert_eq!(Recipe::of(&unpacked).unwrap().unpack, Some(true));
        let mut details = Details::default();
        Recipe::of(&unpacked).unwrap().apply(&mut details);
        assert!(details.unpack, "and is when it's added");

        // Pre-releases: carried along, and pointed out before it's added.
        assert_eq!(recipe.pre_releases, None);
        let betas = App { pre_releases: true, ..app.clone() };
        let recipe = Recipe::parse(&Recipe::of(&betas).unwrap().to_json()).unwrap();
        assert_eq!(recipe.pre_releases, Some(true));
        assert!(recipe.to_review().contains(&("Updates", "Include pre-releases".to_string())));
        let mut details = Details::default();
        recipe.apply(&mut details);
        assert!(details.pre_releases);

        // One updated from a feed: the feed says which file, so no pattern's
        // made up (its version's an unpacked AppImage's folder, besides).
        let feed = "https://download.todesktop.com/241130tqe9q3y/latest-linux.yml";
        let mut from_feed = App { source_url: Some(feed.into()), asset_pattern: None, ..unpacked.clone() };
        from_feed.versions[0].file_name = "1.2.3/AppRun".into();
        let recipe = Recipe::of(&from_feed).unwrap();
        assert_eq!((recipe.source_url.as_str(), recipe.asset_pattern.as_deref()), (feed, None));
        assert_eq!(Recipe::parse(&recipe.to_json()).unwrap(), recipe, "and reads back the same");
        assert!(Recipe::of(&App { source_url: Some("http://example.com/latest-linux.yml".into()), ..from_feed }).is_none(), "not over http");

        // A program that's in the app launcher: it says so, as one may not
        // be told to have a window.
        let program: App = serde_json::from_value(serde_json::json!({
            "name": "Krokiet", "type": "program", "sourceUrl": "https://github.com/qarmin/czkawka", "desktopEntry": true,
            "versions": [{ "versionName": "1.0", "fileName": "linux_krokiet_x86_64", "size": 1, "added": "" }]
        }))
        .unwrap();
        assert_eq!(Recipe::of(&program).unwrap().desktop_entry, Some(true));

        // Nothing to download from: no recipe.
        let local: App = serde_json::from_value(serde_json::json!({ "name": "Tool", "type": "program" })).unwrap();
        assert!(Recipe::of(&local).is_none());
    }

    #[test]
    fn it_fills_in_the_form() {
        let mut details = Details { name: "photocraft-2.0-x86_64".into(), app_id: Some("from.the.file".into()), ..Default::default() };
        let recipe = Recipe::parse(
            r#"{ "name": "PhotoCraft", "sourceUrl": "https://github.com/a/b", "launchOptions": "--fast", "runIn": "version",
                 "keywords": ["photo", "Photo", "editor"] }"#,
        )
        .unwrap();
        recipe.apply(&mut details);
        assert_eq!(details.keywords, ["photo", "editor"], "once each");
        assert_eq!(details.name, "PhotoCraft");
        assert_eq!(details.app_id.as_deref(), Some("from.the.file"), "kept where the recipe says nothing");
        assert_eq!(details.source_url.as_deref(), Some("https://github.com/a/b"));
        assert_eq!(details.launch_options.as_deref(), Some("--fast"));
        assert_eq!(details.run_in, Some(RunIn::Version));
        assert_eq!(recipe.to_review(), [("Launch options", "--fast".to_string()), ("Run in", "Version's folder".to_string())]);
    }

    #[test]
    fn files_are_recipes_by_what_is_in_them() {
        let dir = std::env::temp_dir().join(format!("entwine-recipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, text: &[u8]| {
            std::fs::write(dir.join(name), text).unwrap();
            Recipe::read_file(&dir.join(name))
        };
        assert!(file("anything.txt", br#"  { "sourceUrl": "https://github.com/a/b" }"#).unwrap().is_ok(), "any name");
        let icon = |text: &[u8]| file("icon.json", text).unwrap().unwrap().icon_url;
        assert_eq!(
            icon(br#"{ "sourceUrl": "https://github.com/a/b", "iconUrl": "icons/app.svg" }"#),
            Some(dir.join("icons/app.svg").display().to_string()),
            "next to the recipe"
        );
        assert_eq!(icon(br#"{ "sourceUrl": "https://github.com/a/b", "iconUrl": "https://a.b/i.png" }"#).as_deref(), Some("https://a.b/i.png"));
        assert_eq!(icon(br#"{ "sourceUrl": "https://github.com/a/b", "iconUrl": "  " }"#), None);
        assert!(file("broken.json", b"{ nope").unwrap().is_err(), "JSON-ish but broken: says why");
        assert!(file("app.AppImage", b"\x7fELF\x02\x01").is_none(), "a program isn't one");
        assert!(file("script.sh", b"#!/bin/sh\n").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_icon_can_be_one_of_its_files() {
        let recipe = Recipe::parse(r#"{ "sourceUrl": "https://codeberg.org/a/b", "iconPath": " share/icons/b.svg " }"#).unwrap();
        assert_eq!(recipe.icon_path.as_deref(), Some("share/icons/b.svg"));
        for outside in ["/usr/share/icons/b.svg", "../b.svg", "share/../../b.svg"] {
            let json = format!(r#"{{ "sourceUrl": "https://codeberg.org/a/b", "iconPath": "{outside}" }}"#);
            assert!(Recipe::parse(&json).unwrap_err().contains("“iconPath” isn't a path within"), "{outside}");
        }
        let app: App = serde_json::from_value(serde_json::json!({
            "name": "B", "type": "program", "sourceUrl": "https://codeberg.org/a/b", "iconPath": "share/icons/b.svg",
            "versions": [{ "versionName": "1.0", "fileName": "b", "size": 1, "added": "" }]
        }))
        .unwrap();
        assert!(Recipe::of(&app).unwrap().to_json().contains(r#""iconPath": "share/icons/b.svg""#), "shared with it");
    }
}
