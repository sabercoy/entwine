//! Tests for `State`: its JSON, and the library's rules.

use super::rules::{Committed, folder_name};
use super::*;
use crate::inspect::{Inspection, Kind, Metadata};

fn appimage(version: &str) -> Inspection {
    let file_name = format!("photocraft-{version}.AppImage");
    Inspection {
        path: PathBuf::from("/tmp").join(&file_name),
        file_name,
        kind: Kind::AppImage,
        size: 1000,
        interpreter: None,
        windowed: false,
        needs_missing_fuse: false,
        processor: None,
        meta: Metadata {
            name: Some("PhotoCraft".into()),
            app_id: Some("ai.storyteller.photocraft".into()),
            version: Some(version.into()),
            source_url: Some("https://github.com/storytold/photocraft".into()),
            ..Default::default()
        },
    }
}

/// Where a PhotoCraft file would be dropped: onto its page, once it's in
/// the library (under whatever name), else onto the Library.
fn target(state: &State) -> Target {
    let photocraft = state.apps.iter().find(|app| app.app_id.as_deref() == Some("ai.storyteller.photocraft"));
    photocraft.map_or(Target::NewApp, |app| Target::VersionOf(app.name.clone()))
}

/// What dropping a file there would do, with the form left as it starts.
fn plan(state: &State, info: &Inspection, target: &Target) -> Plan {
    state.plan_with(info, &state.details(info, target), target).unwrap()
}

/// Plan and commit, like a successful drop.
fn drop_file(state: &mut State, version: &str) -> Committed {
    let plan = plan(state, &appimage(version), &target(state));
    if matches!(plan.outcome, Outcome::AlreadyKnown | Outcome::AtLimit { .. } | Outcome::NameTaken) {
        return Committed { outcome: plan.outcome, retired: Vec::new() };
    }
    let expected = plan.outcome.clone();
    let committed = state.commit_plan(plan);
    assert_eq!(committed.outcome, expected, "plan and commit should agree");
    committed
}

fn versions(state: &State) -> Vec<&str> {
    state.apps[0].versions.iter().map(|v| v.version_name.as_str()).collect()
}

fn active(state: &State) -> &str {
    &state.apps[0].active().unwrap().version_name
}

fn pin(state: &mut State, version: &str) {
    state.pin_version("PhotoCraft", Some(version));
}

fn retired_names(committed: &Committed) -> Vec<String> {
    committed.retired.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
}

#[test]
fn unpinned_runs_the_newest_and_keeps_the_newest_three() {
    let mut state = State::default();
    assert_eq!(drop_file(&mut state, "1.0").outcome, Outcome::NewApp);
    drop_file(&mut state, "2.0");
    drop_file(&mut state, "3.0");
    let committed = drop_file(&mut state, "4.0");
    assert_eq!(committed.outcome, Outcome::Active);
    assert_eq!(retired_names(&committed), ["1.0"]);
    assert_eq!(versions(&state), ["2.0", "3.0", "4.0"]);
    assert_eq!(active(&state), "4.0");
    assert!(committed.retired[0].ends_with("Entwine/PhotoCraft/versions/1.0"));
}

#[test]
fn adding_an_older_version_leaves_the_newest_active() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    drop_file(&mut state, "3.0");
    assert_eq!(drop_file(&mut state, "2.0").outcome, Outcome::NotActive { active: "3.0".into() });
    assert_eq!(versions(&state), ["1.0", "2.0", "3.0"]);

    // At the limit, but there's an older version to make room with.
    let committed = drop_file(&mut state, "1.5");
    assert_eq!(committed.outcome, Outcome::NotActive { active: "3.0".into() });
    assert_eq!(retired_names(&committed), ["1.0"]);
    assert_eq!(versions(&state), ["1.5", "2.0", "3.0"]);
}

#[test]
fn at_limit_when_room_needs_a_newer_version_removed() {
    let mut state = State::default();
    for v in ["2.0", "3.0", "4.0"] {
        drop_file(&mut state, v);
    }
    assert_eq!(drop_file(&mut state, "1.0").outcome, Outcome::AtLimit { limit: 3, pinned: None });
    assert_eq!(versions(&state), ["2.0", "3.0", "4.0"], "nothing changes");
    assert_eq!(active(&state), "4.0");
}

#[test]
fn at_limit_after_another_drop_retires_the_installed_copy() {
    let mut state = State::default();
    drop_file(&mut state, "2.0");
    drop_file(&mut state, "3.0");
    // 1.0 fits when planned...
    let plan = plan(&state, &appimage("1.0"), &target(&state));
    assert_eq!(plan.outcome, Outcome::NotActive { active: "3.0".into() });
    // ...but 4.0 finishes installing first.
    drop_file(&mut state, "4.0");
    let committed = state.commit_plan(plan);
    assert_eq!(committed.outcome, Outcome::AtLimit { limit: 3, pinned: None });
    assert_eq!(retired_names(&committed), ["1.0"]);
    assert_eq!(versions(&state), ["2.0", "3.0", "4.0"]);
}

#[test]
fn pinned_stays_active_while_updates_fill_the_limit() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    pin(&mut state, "1.0");
    assert_eq!(drop_file(&mut state, "2.0").outcome, Outcome::NotActive { active: "1.0".into() });
    assert!(state.update_blocked(&state.apps[0]).is_none());
    drop_file(&mut state, "3.0");
    assert_eq!(active(&state), "1.0");

    // Full, and the pinned version is the oldest: no room for 4.0.
    let blocked = state.update_blocked(&state.apps[0]).unwrap();
    assert!(blocked.contains("1.0 is pinned"), "{blocked}");
    assert_eq!(drop_file(&mut state, "4.0").outcome, Outcome::AtLimit { limit: 3, pinned: Some("1.0".into()) });
    assert_eq!(versions(&state), ["1.0", "2.0", "3.0"], "nothing changes");

    // Unpinning lets updates in again, and the newest runs.
    state.pin_version("PhotoCraft", None);
    assert!(state.update_blocked(&state.apps[0]).is_none());
    assert_eq!(drop_file(&mut state, "4.0").outcome, Outcome::Active);
    assert_eq!(active(&state), "4.0");
}

#[test]
fn versions_older_than_the_pinned_one_make_room() {
    let mut state = State::default();
    for v in ["1.0", "2.0", "3.0"] {
        drop_file(&mut state, v);
    }
    pin(&mut state, "2.0");
    assert!(state.update_blocked(&state.apps[0]).is_none());
    let committed = drop_file(&mut state, "4.0");
    assert_eq!(committed.outcome, Outcome::NotActive { active: "2.0".into() });
    assert_eq!(retired_names(&committed), ["1.0"]);
    assert_eq!(active(&state), "2.0");
    // Now the pinned one is the oldest.
    assert!(state.update_blocked(&state.apps[0]).is_some());
}

#[test]
fn per_app_version_limit_wins() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    state.apps[0].overrides.version_limit = Some(VersionLimit::Keep(1));
    let committed = drop_file(&mut state, "2.0");
    assert_eq!(retired_names(&committed), ["1.0"]);
    assert_eq!(versions(&state), ["2.0"]);

    // A limit of 1 with a pin leaves no room at all; unlimited always has some.
    pin(&mut state, "2.0");
    assert!(state.update_blocked(&state.apps[0]).is_some());
    state.apps[0].overrides.version_limit = Some(VersionLimit::Unlimited);
    assert!(state.update_blocked(&state.apps[0]).is_none());
}

#[test]
fn duplicate_is_already_known() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    assert_eq!(drop_file(&mut state, "1.0").outcome, Outcome::AlreadyKnown);
}

#[test]
fn destination_uses_existing_folder_name() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    state.apps[0].name = "My Photo Editor".into();
    let plan = plan(&state, &appimage("2.0"), &target(&state));
    assert!(plan.destination.ends_with("Entwine/My Photo Editor/versions/2.0/core/photocraft-2.0.AppImage"));
}

#[test]
fn never_retires_outside_the_library() {
    let state = State::default();
    assert!(state.version_folder("PhotoCraft", "..").is_none());
    assert!(state.version_folder("..", "1.0").is_none());
    assert!(state.version_folder("PhotoCraft", "1.0").is_some());
}

#[test]
fn json_round_trip_and_defaults() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let json = serde_json::to_string_pretty(&state).unwrap();
    assert!(json.contains(r#""autoUpdate": "daily""#));
    assert!(json.contains(r#""makeExecutable": true"#));
    assert!(json.contains(r#""libraryLayout": "list""#));
    assert!(json.contains(r#""gridIconSize": 64"#));
    assert!(json.contains(r#""pinnedVersion": null"#));
    assert!(json.contains(r#""sha256": null"#));
    assert!(!json.contains("launchOptions"), "left out while empty");
    let back: State = serde_json::from_str(&json).unwrap();
    assert_eq!(back.apps[0].versions.len(), 1);
    state.apps[0].launch_options = "-v".into();
    let json = serde_json::to_string(&state).unwrap();
    assert!(json.contains(r#""launchOptions":"-v""#));
    assert_eq!(serde_json::from_str::<State>(&json).unwrap().apps[0].launch_options, "-v");

    let partial: State = serde_json::from_str(r#"{ "defaults": { "autoUpdate": "off" } }"#).unwrap();
    assert_eq!(partial.defaults.auto_update, AutoUpdate::Off);
    assert_eq!(partial.defaults.version_limit, VersionLimit::Keep(3));
    assert_eq!(partial.library_layout, LibraryLayout::List);
    assert_eq!(partial.grid_icon_size, 64);
}

#[test]
fn library_operations() {
    let mut state = State::default();
    for v in ["1.0", "2.0"] {
        drop_file(&mut state, v);
    }
    // Pinning a version that isn't there changes nothing.
    pin(&mut state, "9.9");
    assert_eq!(state.apps[0].pinned_version, None);

    // Removing the active (newest) version: the next newest takes over.
    let folder = state.remove_version("PhotoCraft", "2.0").unwrap();
    assert!(folder.ends_with("Entwine/PhotoCraft/versions/2.0"));
    assert_eq!(versions(&state), ["1.0"]);
    assert_eq!(active(&state), "1.0");
    assert!(state.version_files("PhotoCraft")[0].ends_with("PhotoCraft/versions/1.0/core/photocraft-1.0.AppImage"));
    assert_eq!(state.remove_version("PhotoCraft", "1.0").unwrap_err(), "This is the app's only version; remove the app instead");

    // Removing the pinned version unpins.
    drop_file(&mut state, "2.0");
    pin(&mut state, "1.0");
    state.remove_version("PhotoCraft", "1.0").unwrap();
    assert_eq!(state.apps[0].pinned_version, None);
    assert_eq!(active(&state), "2.0");

    assert!(state.remove_app("PhotoCraft").unwrap().ends_with("Entwine/PhotoCraft"));
    assert!(state.apps.is_empty());
}

#[test]
fn executable_comes_from_global_then_from_the_app() {
    let mut state = State { make_executable: false, ..Default::default() };
    drop_file(&mut state, "1.0");
    assert!(!state.apps[0].executable);
    state.make_executable = true;
    state.apps[0].executable = false;
    // New versions follow the app, not the global default.
    assert!(!plan(&state, &appimage("2.0"), &target(&state)).entry.executable);
}

#[test]
fn different_app_with_the_same_name_is_refused() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let mut other = appimage("2.0");
    other.meta.app_id = Some("com.example.other".into());
    other.meta.source_url = None;
    assert_eq!(plan(&state, &other, &Target::NewApp).outcome, Outcome::NameTaken);

    // If it slips through (another drop finished first), only the
    // installed file is retired, never the other app's folder.
    let committed = state.commit_plan(plan(&state, &other, &Target::NewApp));
    assert_eq!(committed.outcome, Outcome::NameTaken);
    assert!(committed.retired[0].ends_with("Entwine/PhotoCraft/versions/2.0/core/photocraft-2.0.AppImage"));
    assert_eq!(state.apps.len(), 1);
}

#[test]
fn clashing_app_can_be_added_under_another_name() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let mut other = appimage("2.0");
    other.meta.app_id = Some("com.example.other".into());
    other.meta.source_url = None;
    let mut details = state.details(&other, &Target::NewApp);
    assert_eq!(state.plan_with(&other, &details, &Target::NewApp).unwrap().outcome, Outcome::NameTaken);
    details.name = "Other Editor".into();
    let plan = state.plan_with(&other, &details, &Target::NewApp).unwrap();
    assert_eq!(plan.outcome, Outcome::NewApp);
    assert!(plan.destination.ends_with("Entwine/Other Editor/versions/2.0/core/photocraft-2.0.AppImage"));
    state.commit_plan(plan);
    assert_eq!(state.apps.len(), 2);
}

#[test]
fn names_are_checked() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    assert_eq!(state.check_new_name(None, "  Fresh  "), Ok("Fresh".into()));
    assert!(state.check_new_name(None, "").is_err());
    assert!(state.check_new_name(None, "a/b").is_err());
    assert!(state.check_new_name(None, ".hidden").is_err());
    assert!(state.check_new_name(None, "PhotoCraft").is_err());
    // Renaming an app to its own name (or changing only its case) is fine.
    assert!(state.check_new_name(Some("PhotoCraft"), "PhotoCraft").is_ok());
    assert!(state.check_new_name(Some("PhotoCraft"), "photocraft").is_ok());
}

#[test]
fn rename_moves_the_folder() {
    let root = std::env::temp_dir().join(format!("entwine-rename-{}", std::process::id()));
    let mut state = State { defaults: Defaults { library_location: root.clone(), ..Default::default() }, ..Default::default() };
    drop_file(&mut state, "1.0");
    fs::create_dir_all(root.join("PhotoCraft/1.0")).unwrap();
    fs::write(root.join("PhotoCraft/1.0/photocraft-1.0.AppImage"), "x").unwrap();

    assert_eq!(state.rename_app("PhotoCraft", "Photo Editor"), Ok("Photo Editor".into()));
    assert!(root.join("Photo Editor/1.0/photocraft-1.0.AppImage").exists());
    assert!(!root.join("PhotoCraft").exists());
    assert_eq!(state.apps[0].name, "Photo Editor");
    // New versions of it still find it (by app id) and go to the new folder.
    let plan = plan(&state, &appimage("2.0"), &target(&state));
    assert!(plan.destination.starts_with(root.join("Photo Editor")));

    // Won't rename onto a folder that's already there.
    fs::create_dir_all(root.join("Taken")).unwrap();
    assert!(state.rename_app("Photo Editor", "Taken").unwrap_err().contains("already a folder"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn missing_versions_can_be_removed_or_restored() {
    let mut state = State::default();
    for v in ["1.0", "2.0"] {
        drop_file(&mut state, v);
    }
    // A missing newest version: the newest that's there runs instead.
    state.apps[0].versions[1].missing = true;
    assert_eq!(active(&state), "1.0");
    // A missing pinned version stays pinned (its drive may be unplugged).
    pin(&mut state, "2.0");
    assert!(state.apps[0].active_missing());

    // Dropping its file again restores it (it isn't "already known").
    assert_eq!(drop_file(&mut state, "2.0").outcome, Outcome::Active);
    assert_eq!(versions(&state), ["1.0", "2.0"]);
    assert!(!state.apps[0].active_missing());

    // Or remove it: allowed even though it's pinned, and 1.0 takes over.
    state.apps[0].versions[1].missing = true;
    state.remove_version("PhotoCraft", "2.0").unwrap();
    assert_eq!(active(&state), "1.0");

    // Removing the last version removes the app.
    state.apps[0].versions[0].missing = true;
    state.remove_version("PhotoCraft", "1.0").unwrap();
    assert!(state.apps.is_empty());
}

#[test]
fn adopt_adds_without_moving_or_retiring() {
    let mut state = State { defaults: Defaults { version_limit: VersionLimit::Keep(1), ..Default::default() }, ..Default::default() };
    assert_eq!(state.adopt(&appimage("1.0"), "Found App", "v1", false), Some(Outcome::NewApp));
    assert_eq!(state.apps[0].name, "Found App");
    assert!(!state.apps[0].executable);
    // Over the limit of 1, but adopting never removes anything.
    assert_eq!(state.adopt(&appimage("2.0"), "Found App", "v2", false), Some(Outcome::Active));
    assert_eq!(state.apps[0].versions.len(), 2);
    assert_eq!(state.adopt(&appimage("2.0"), "Found App", "v2", false), Some(Outcome::AlreadyKnown));
}

#[test]
fn unlimited_keeps_everything() {
    let mut state = State { defaults: Defaults { version_limit: VersionLimit::Unlimited, ..Default::default() }, ..Default::default() };
    for v in ["1.0", "2.0", "3.0", "4.0", "5.0"] {
        assert!(drop_file(&mut state, v).retired.is_empty());
    }
    assert_eq!(versions(&state).len(), 5);
    // Older than everything is fine too: there's no limit to be at.
    assert_eq!(drop_file(&mut state, "0.1").outcome, Outcome::NotActive { active: "5.0".into() });
}

#[test]
fn limit_cannot_go_below_existing_versions() {
    let mut state = State { defaults: Defaults { version_limit: VersionLimit::Unlimited, ..Default::default() }, ..Default::default() };
    for v in ["1.0", "2.0", "3.0", "4.0"] {
        drop_file(&mut state, v);
    }
    let app = &state.apps[0];
    assert!(state.limit_problem(app, VersionLimit::Keep(3)).unwrap().contains("has 4 versions"));
    assert!(state.limit_problem(app, VersionLimit::Keep(4)).is_none());
    assert!(state.limit_problem(app, VersionLimit::Unlimited).is_none());
    assert_eq!(state.min_global_limit(), 4);
    assert!(state.global_limit_problem(VersionLimit::Keep(2)).is_some());

    // With its own override, the app no longer limits the global setting.
    state.apps[0].overrides.version_limit = Some(VersionLimit::Unlimited);
    assert_eq!(state.min_global_limit(), 1);
    assert!(state.global_limit_problem(VersionLimit::Keep(2)).is_none());
}

#[test]
fn install_location_is_saved_relative_to_home() {
    let home = glib::home_dir();
    let json = |path: PathBuf| {
        let state = State { defaults: Defaults { library_location: path, ..Default::default() }, ..Default::default() };
        serde_json::to_value(&state).unwrap()["defaults"]["libraryLocation"].as_str().unwrap().to_string()
    };
    assert_eq!(json(home.join("Apps/Entwine")), "~/Apps/Entwine");
    assert_eq!(json(home.clone()), "~");
    assert_eq!(json("/mnt/games/Entwine".into()), "/mnt/games/Entwine");
    // A folder that only starts with the same letters isn't in it.
    let mut sibling = home.clone().into_os_string();
    sibling.push("2");
    assert_eq!(json(PathBuf::from(&sibling)), PathBuf::from(&sibling).to_str().unwrap());

    let read = |path: &str| {
        let text = serde_json::json!({ "defaults": { "libraryLocation": path } }).to_string();
        serde_json::from_str::<State>(&text).unwrap().defaults.library_location
    };
    assert_eq!(read("~/Apps/Entwine"), home.join("Apps/Entwine"));
    assert_eq!(read("~"), home);
    assert_eq!(read("/mnt/games/Entwine"), PathBuf::from("/mnt/games/Entwine"));
    assert_eq!(read("~other/Apps"), PathBuf::from("~other/Apps"));
}

#[test]
fn version_limit_json() {
    let state: State = serde_json::from_str(r#"{ "defaults": { "versionLimit": "unlimited" } }"#).unwrap();
    assert_eq!(state.defaults.version_limit, VersionLimit::Unlimited);
    let json = serde_json::to_string(&state).unwrap();
    assert!(json.contains(r#""versionLimit":"unlimited""#));
    let state: State = serde_json::from_str(r#"{ "defaults": { "versionLimit": 5 } }"#).unwrap();
    assert_eq!(state.defaults.version_limit, VersionLimit::Keep(5));
}

#[test]
fn folder_names() {
    assert_eq!(folder_name("AC/DC Player"), "AC-DC Player");
    assert_eq!(folder_name(".."), "Unnamed");
    assert_eq!(folder_name("  .hidden "), "hidden");
}

#[test]
fn form_details_start_from_the_file() {
    let state = State::default();
    let details = state.details(&appimage("2.0"), &Target::NewApp);
    assert_eq!(details.name, "PhotoCraft");
    assert_eq!(details.version, "2.0");
    assert_eq!(details.app_id.as_deref(), Some("ai.storyteller.photocraft"));
    assert!(details.executable, "new apps start with the global makeExecutable");

    // A file without a version gets a placeholder that's a usable folder name.
    let mut info = appimage("2.0");
    info.meta.version = None;
    let details = state.details(&info, &Target::NewApp);
    assert!(details.version.starts_with("unversioned-"));
    assert!(is_plain(&details.version));
}

#[test]
fn keywords_as_typed() {
    assert_eq!(parse_keywords(" photo, image;editor  PHOTO,, "), ["photo", "image", "editor"]);
    assert!(parse_keywords(" , ").is_empty());
}

#[test]
fn tests_never_use_the_real_library() {
    let location = State::default().defaults.library_location;
    assert!(location.starts_with(std::env::temp_dir()), "{}", location.display());
}

#[test]
fn form_details_use_the_library_name_for_a_new_version() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    state.rename_app("PhotoCraft", "My Photo Editor").unwrap();
    let target = Target::VersionOf("My Photo Editor".into());
    assert_eq!(state.details(&appimage("2.0"), &target).name, "My Photo Editor");
}

#[test]
fn form_changes_are_planned() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let info = appimage("2.0");
    let target = Target::VersionOf("PhotoCraft".into());

    // A different version name than the file's.
    let mut details = state.details(&info, &target);
    details.version = "2.0-beta".into();
    let plan = state.plan_with(&info, &details, &target).unwrap();
    assert_eq!(plan.outcome, Outcome::Active);
    assert!(plan.destination.ends_with("Entwine/PhotoCraft/versions/2.0-beta/core/photocraft-2.0.AppImage"));
    assert!(plan.core_folder().ends_with("Entwine/PhotoCraft/versions/2.0-beta/core"));
    assert!(plan.version_folder().ends_with("Entwine/PhotoCraft/versions/2.0-beta"));

    // Typing the version that's already there.
    details.version = "1.0".into();
    assert_eq!(state.plan_with(&info, &details, &target).unwrap().outcome, Outcome::AlreadyKnown);
}

#[test]
fn form_values_are_kept_for_a_new_app() {
    let mut state = State::default();
    let info = appimage("1.0");
    let mut details = state.details(&info, &Target::NewApp);
    details.homepage_url = Some("https://photocraft.example".into());
    details.asset_pattern = Some("photocraft-*.AppImage".into());
    details.executable = false;
    let plan = state.plan_with(&info, &details, &Target::NewApp).unwrap();
    state.commit_plan(plan);
    let app = state.app("PhotoCraft").unwrap();
    assert_eq!(app.homepage_url.as_deref(), Some("https://photocraft.example"));
    assert_eq!(app.asset_pattern.as_deref(), Some("photocraft-*.AppImage"));
    assert!(!app.executable);
}

/// A script, which says nothing about itself but its file name.
fn script(file_name: &str, size: u64) -> Inspection {
    Inspection {
        path: PathBuf::from("/tmp").join(file_name),
        file_name: file_name.into(),
        kind: Kind::Script,
        size,
        interpreter: Some("bash".into()),
        windowed: false,
        needs_missing_fuse: false,
        processor: None,
        meta: Metadata { name: Some("backup".into()), version: Some("1.0".into()), ..Default::default() },
    }
}

#[test]
fn library_drop_of_an_app_in_the_library_belongs_on_its_page() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    state.rename_app("PhotoCraft", "Editor").unwrap();
    // Recognised by its app ID, whatever the names.
    assert_eq!(plan(&state, &appimage("2.0"), &Target::NewApp).outcome, Outcome::BelongsTo { app: "Editor".into() });

    // ... and by where it's released, when there's no app ID.
    let mut info = appimage("2.0");
    info.meta.app_id = None;
    assert_eq!(plan(&state, &info, &Target::NewApp).outcome, Outcome::BelongsTo { app: "Editor".into() });
}

#[test]
fn a_name_alone_never_makes_a_version() {
    let mut state = State::default();
    let first = plan(&state, &script("backup.sh", 10), &Target::NewApp);
    state.commit_plan(first);
    // Another script with the same name, dropped on the Library: a new
    // app, which needs a name of its own.
    let other = script("backup.sh", 20);
    assert_eq!(plan(&state, &other, &Target::NewApp).outcome, Outcome::NameTaken);
    // Dropped on the app's page instead: a new version of it.
    let mut details = state.details(&other, &Target::VersionOf("backup".into()));
    details.version = "2.0".into();
    let plan = state.plan_with(&other, &details, &Target::VersionOf("backup".into())).unwrap();
    assert_eq!(plan.outcome, Outcome::Active);
}

#[test]
fn page_drop_of_a_different_app_is_refused() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let backup = plan(&state, &script("backup.sh", 10), &Target::NewApp);
    state.commit_plan(backup);
    let onto_backup = Target::VersionOf("backup".into());

    // PhotoCraft, dropped on backup's page: it's another app in the library.
    let plan_of = |info: &Inspection| plan(&state, info, &onto_backup).outcome;
    assert_eq!(plan_of(&appimage("2.0")), Outcome::DifferentApp { other: Some("PhotoCraft".into()) });

    // An app that isn't in the library, but whose ID isn't PhotoCraft's,
    // dropped on PhotoCraft's page: not a version of it.
    let mut stranger = appimage("2.0");
    stranger.meta.app_id = Some("com.example.stranger".into());
    stranger.meta.source_url = None;
    let onto_photocraft = Target::VersionOf("PhotoCraft".into());
    assert_eq!(plan(&state, &stranger, &onto_photocraft).outcome, Outcome::DifferentApp { other: None });

    // A script dropped on an AppImage's page: a different type of file,
    // so a different app, though nothing else tells them apart.
    assert_eq!(
        plan(&state, &script("photocraft.sh", 10), &onto_photocraft).outcome,
        Outcome::DifferentType { file: AppType::Script, app: AppType::AppImage }
    );

    // A version it already has.
    assert_eq!(plan(&state, &appimage("1.0"), &onto_photocraft).outcome, Outcome::AlreadyKnown);
}

#[test]
fn commit_after_the_app_is_removed() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let plan = plan(&state, &appimage("2.0"), &Target::VersionOf("PhotoCraft".into()));
    state.remove_app("PhotoCraft");
    let committed = state.commit_plan(plan);
    assert_eq!(committed.outcome, Outcome::AppGone);
    assert!(committed.retired[0].ends_with("Entwine/PhotoCraft/versions/2.0/core/photocraft-2.0.AppImage"));
    assert!(state.apps.is_empty());
}

#[test]
fn folder_name_checks() {
    assert_eq!(check_folder_name("  1.2.3 ").as_deref(), Ok("1.2.3"));
    assert!(check_folder_name("").is_err());
    assert!(check_folder_name("a/b").is_err());
    assert!(check_folder_name(".hidden").is_err());
}

#[test]
fn form_settings_go_with_a_new_app() {
    let mut state = State::default();
    let info = appimage("1.0");
    let mut details = state.details(&info, &Target::NewApp);
    assert_eq!(details.overrides, Some(Overrides::default()), "a new app starts with the global settings");
    assert_eq!(details.launch_options.as_deref(), Some(""));
    details.overrides = Some(Overrides { auto_update: Some(AutoUpdate::Off), version_limit: Some(VersionLimit::Keep(5)), ..Default::default() });
    details.launch_options = Some("--port 6333".into());
    let plan = state.plan_with(&info, &details, &Target::NewApp).unwrap();
    state.commit_plan(plan);
    let app = state.app("PhotoCraft").unwrap();
    assert_eq!(app.overrides.auto_update, Some(AutoUpdate::Off));
    assert_eq!(app.overrides.version_limit, Some(VersionLimit::Keep(5)));
    assert_eq!(app.launch_options, "--port 6333");
}

#[test]
fn form_can_raise_the_limit_to_make_room() {
    let mut state = State::default();
    for v in ["2.0", "3.0", "4.0"] {
        drop_file(&mut state, v);
    }
    pin(&mut state, "2.0");
    let info = appimage("5.0");
    let target = Target::VersionOf("PhotoCraft".into());

    // At the limit of 3, with the oldest pinned: no room.
    let mut details = state.details(&info, &target);
    assert!(matches!(state.plan_with(&info, &details, &target).unwrap().outcome, Outcome::AtLimit { .. }));

    // A limit of 4 chosen in the form makes room, and becomes the app's own.
    details.overrides = Some(Overrides { version_limit: Some(VersionLimit::Keep(4)), ..Default::default() });
    let plan = state.plan_with(&info, &details, &target).unwrap();
    assert_eq!(plan.outcome, Outcome::NotActive { active: "2.0".into() });
    let committed = state.commit_plan(plan);
    assert!(committed.retired.is_empty());
    let app = state.app("PhotoCraft").unwrap();
    assert_eq!(app.versions.len(), 4);
    assert_eq!(app.overrides.version_limit, Some(VersionLimit::Keep(4)));
}

#[test]
fn form_starts_with_an_existing_apps_settings_and_updates_keep_them() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let own = Overrides { auto_update: Some(AutoUpdate::Hourly), version_limit: Some(VersionLimit::Unlimited), ..Default::default() };
    state.app_mut("PhotoCraft").unwrap().overrides = own.clone();
    state.app_mut("PhotoCraft").unwrap().launch_options = "%command% -f".into();
    let details = state.details(&appimage("2.0"), &Target::VersionOf("PhotoCraft".into()));
    assert_eq!(details.overrides, Some(own.clone()));
    assert_eq!(details.launch_options.as_deref(), Some("%command% -f"));

    // An update (which plans without the form) leaves them as they are.
    let plan = state.plan_update(&appimage("2.0"), "PhotoCraft", None, true).unwrap();
    state.commit_plan(plan);
    assert_eq!(state.app("PhotoCraft").unwrap().overrides, own);
    assert_eq!(state.app("PhotoCraft").unwrap().launch_options, "%command% -f");
}

#[test]
fn an_appimage_that_cant_run_as_it_is_is_unpacked() {
    let mut state = State::default();
    let stuck = |version: &str| Inspection { needs_missing_fuse: true, ..appimage(version) };
    let new = plan(&state, &stuck("1.0"), &Target::NewApp);
    assert!(new.version().unpacked && new.entry.unpack);
    assert_eq!(new.version().file_name, "AppRun");
    assert_eq!(new.destination.file_name().unwrap(), "AppRun");
    assert_eq!(new.core_folder().file_name().unwrap(), CORE);
    assert_eq!(new.entry.asset_pattern.as_deref(), Some("photocraft-*.AppImage"), "updates look for AppImages still");
    state.commit_plan(new);

    // Its new versions are, too, even one that would run as it is...
    let next = plan(&state, &appimage("2.0"), &target(&state));
    assert_eq!(next.outcome, Outcome::Active);
    assert!(next.version().unpacked);
    state.commit_plan(next);
    // ...but not one that's in an archive (see `Addition::can_unpack`).
    let in_archive = state.plan_update(&appimage("3.0"), "PhotoCraft", None, false).unwrap();
    assert!(!in_archive.version().unpacked);
    // A program or script never is.
    let script = Inspection { needs_missing_fuse: true, ..script("backup.sh", 10) };
    let mut details = state.details(&script, &Target::NewApp);
    details.unpack = true;
    assert!(!state.plan_with(&script, &details, &Target::NewApp).unwrap().version().unpacked);

    // Saved only for what's unpacked.
    let json = serde_json::to_value(&state).unwrap();
    assert_eq!(json["apps"][0]["unpack"], true);
    assert_eq!(json["apps"][0]["versions"][1]["unpacked"], true);
    let mut other = State::default();
    drop_file(&mut other, "1.0");
    let json = serde_json::to_string(&other).unwrap();
    assert!(!json.contains("unpack"), "{json}");
}

#[test]
fn an_app_kept_elsewhere_is_found_and_added_to_there() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let elsewhere = PathBuf::from("/mnt/no-such-drive/Apps");
    state.app_mut("PhotoCraft").unwrap().overrides.library_location = Some(elsewhere.clone());

    assert_eq!(state.location_of("PhotoCraft"), elsewhere);
    assert_eq!(state.app_folder("PhotoCraft"), Some(elsewhere.join("PhotoCraft")));
    let version = &state.app("PhotoCraft").unwrap().versions[0];
    assert_eq!(state.version_file("PhotoCraft", version), Some(elsewhere.join("PhotoCraft/versions/1.0/core/photocraft-1.0.AppImage")));
    // Not there (a drive that isn't connected): no updates, and says why.
    assert!(state.location_problem("PhotoCraft").unwrap().contains("Is its drive connected?"));
    assert!(state.update_blocked(state.app("PhotoCraft").unwrap()).is_some());
    // An app not in the library would go in the library folder.
    assert_eq!(state.location_of("Unknown"), state.defaults.library_location);

    // A new version goes with it, and keeps it there.
    let plan = plan(&state, &appimage("2.0"), &target(&state));
    assert_eq!(plan.destination, elsewhere.join("PhotoCraft/versions/2.0/core/photocraft-2.0.AppImage"));
    assert_eq!(plan.location(), elsewhere);
    assert_eq!(plan.data_folder(), elsewhere.join("PhotoCraft/data"));
    state.commit_plan(plan);
    assert_eq!(state.app("PhotoCraft").unwrap().overrides.library_location, Some(elsewhere.clone()));
    // Even if the form had said otherwise: only moving it changes where it is.
    let info = appimage("3.0");
    let mut details = state.details(&info, &target(&state));
    details.overrides.as_mut().unwrap().library_location = None;
    let plan = state.plan_with(&info, &details, &target(&state)).unwrap();
    assert!(plan.destination.starts_with(&elsewhere));
    state.commit_plan(plan);
    assert_eq!(state.app("PhotoCraft").unwrap().overrides.library_location, Some(elsewhere));
}

#[test]
fn a_new_app_can_go_elsewhere() {
    let mut state = State::default();
    let info = appimage("1.0");
    let elsewhere = PathBuf::from("/mnt/big");
    let mut details = state.details(&info, &Target::NewApp);
    details.overrides.as_mut().unwrap().library_location = Some(elsewhere.clone());
    let planned = state.plan_with(&info, &details, &Target::NewApp).unwrap();
    assert_eq!(planned.destination, elsewhere.join("PhotoCraft/versions/1.0/core/photocraft-1.0.AppImage"));
    assert_eq!(planned.data_folder(), elsewhere.join("PhotoCraft/data"));
    state.commit_plan(planned);
    assert_eq!(state.app_folder("PhotoCraft"), Some(elsewhere.join("PhotoCraft")));

    // A different app with that name, into the library folder: refused,
    // and only the file it installed is retired, not the other app's.
    let mut other = appimage("1.0");
    other.meta.app_id = Some("com.example.other".into());
    other.meta.source_url = None;
    let plan = plan(&state, &other, &Target::NewApp);
    assert_eq!(plan.outcome, Outcome::NameTaken);
    let installed = plan.destination.clone();
    assert!(installed.starts_with(&state.defaults.library_location));
    assert_eq!(state.commit_plan(plan).retired, [installed]);
}

#[test]
fn rename_stays_where_the_app_is_kept() {
    let base = std::env::temp_dir().join(format!("entwine-rename-elsewhere-{}", std::process::id()));
    let (library, elsewhere) = (base.join("library"), base.join("elsewhere"));
    let mut state = State { defaults: Defaults { library_location: library.clone(), ..Default::default() }, ..Default::default() };
    drop_file(&mut state, "1.0");
    state.app_mut("PhotoCraft").unwrap().overrides.library_location = Some(elsewhere.clone());
    fs::create_dir_all(elsewhere.join("PhotoCraft/versions")).unwrap();

    assert_eq!(state.rename_app("PhotoCraft", "Photo Editor"), Ok("Photo Editor".into()));
    assert!(elsewhere.join("Photo Editor/versions").is_dir());
    assert!(!library.join("Photo Editor").exists());
    assert_eq!(state.app_folder("Photo Editor"), Some(elsewhere.join("Photo Editor")));
    fs::remove_dir_all(&base).unwrap();
}

#[test]
fn an_apps_own_location_is_saved_relative_to_home() {
    let mut state = State::default();
    drop_file(&mut state, "1.0");
    let json = |state: &State| serde_json::to_value(state).unwrap()["apps"][0]["overrides"]["libraryLocation"].clone();
    assert_eq!(json(&state), serde_json::Value::Null, "none: the library folder");
    state.apps[0].overrides.library_location = Some(glib::home_dir().join("Big/Apps"));
    assert_eq!(json(&state), "~/Big/Apps");
    let back: State = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
    assert_eq!(back.apps[0].overrides.library_location, Some(glib::home_dir().join("Big/Apps")));
    // From before there was one: none.
    let old: State = serde_json::from_str(r#"{ "apps": [{ "name": "A", "type": "appImage", "overrides": { "versionLimit": 2 } }] }"#).unwrap();
    assert_eq!(old.apps[0].overrides.library_location, None);
}

#[test]
fn a_file_that_cant_be_loaded_is_kept_and_said() {
    let dir = std::env::temp_dir().join(format!("entwine-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("entwine.json");
    let broken = dir.join("entwine.json.broken");

    // Missing: a new library, nothing to say.
    let (state, problem) = super::read::<State>(&path);
    assert!(state.apps.is_empty() && problem.is_none());

    // Not valid: moved aside, never saved over.
    std::fs::write(&path, "{ not json").unwrap();
    let (state, problem) = super::read::<State>(&path);
    assert!(state.apps.is_empty());
    assert!(problem.unwrap().contains("isn't valid"));
    assert_eq!(std::fs::read_to_string(&broken).unwrap(), "{ not json");
    assert!(!path.exists());

    // Can't be read (a folder in its place, here): the same.
    std::fs::remove_file(&broken).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (_, problem) = super::read::<State>(&path);
    assert!(problem.unwrap().contains("couldn't be read"));
    assert!(broken.is_dir() && !path.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
