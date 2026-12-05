//! Tests for `ops`, against a library in a folder of their own.

use super::*;
use crate::state::{App, Defaults};
use gtk::glib;

fn sample(name: &str, versions: &[&str]) -> App {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "type": "appImage",
        "versions": versions.iter().map(|v| serde_json::json!({
            "versionName": v, "fileName": format!("{name}-{v}.AppImage"), "size": 1, "added": ""
        })).collect::<Vec<_>>(),
    }))
    .unwrap()
}

/// A library whose folders aren't on disk, so nothing goes to the
/// Trash (something already gone counts as moved there).
fn library(apps: &[(&str, &[&str])]) -> State {
    let library_location = std::env::temp_dir().join(format!("entwine-ops-{}-not-there", std::process::id()));
    State {
        defaults: Defaults { library_location, ..Default::default() },
        apps: apps.iter().map(|(name, versions)| sample(name, versions)).collect(),
        ..Default::default()
    }
}

fn names(state: &State) -> Vec<&str> {
    state.apps.iter().map(|app| app.name.as_str()).collect()
}

#[test]
fn removing_an_app() {
    let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["2.0"])]);
    let done = remove_app(&mut state, "Foo").unwrap();
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    assert_eq!(names(&state), ["Bar"]);
    assert_eq!(remove_app(&mut state, "Foo"), Err("“Foo” isn't in the library".into()));
}

#[test]
fn removing_versions() {
    let mut state = library(&[("Foo", &["1.0", "2.0"])]);
    state.pin_version("Foo", Some("2.0"));
    remove_version(&mut state, "Foo", "2.0").unwrap();
    let foo = state.app("Foo").unwrap();
    assert_eq!(foo.versions.len(), 1);
    assert_eq!(foo.pinned_version, None, "removing the pinned version unpins");
    assert!(remove_version(&mut state, "Foo", "1.0").is_err(), "the only version stays");
    assert!(remove_version(&mut state, "Foo", "3.0").is_err());

    // ...unless its file is missing: then the app goes with it.
    state.app_mut("Foo").unwrap().versions[0].missing = true;
    let done = remove_version(&mut state, "Foo", "1.0").unwrap();
    assert!(done.message.contains("no longer in the library"), "{}", done.message);
    assert!(state.apps.is_empty());
}

#[test]
fn renaming() {
    let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["1.0"])]);
    let (new, _) = rename_app(&mut state, "Foo", "  Baz ").unwrap();
    assert_eq!(new, "Baz");
    assert_eq!(names(&state), ["Baz", "Bar"]);
    assert!(rename_app(&mut state, "Baz", "Bar").is_err(), "names are unique");
    assert!(rename_app(&mut state, "Foo", "Qux").is_err(), "Foo is gone");
}

#[test]
fn pinning() {
    let mut state = library(&[("Foo", &["1.0", "2.0"])]);
    pin(&mut state, "Foo", Some("1.0")).unwrap();
    assert_eq!(state.app("Foo").unwrap().active().unwrap().version_name, "1.0");
    assert!(pin(&mut state, "Foo", Some("3.0")).is_err());
    pin(&mut state, "Foo", None).unwrap();
    assert_eq!(state.app("Foo").unwrap().active().unwrap().version_name, "2.0");
    assert!(pin(&mut state, "Foo", None).unwrap().message.contains("isn't pinned"));
}

#[test]
fn rescanning_finds_missing_and_unknown_files() {
    let mut state = library(&[("Foo", &["1.0", "2.0"])]);
    let root = std::env::temp_dir().join(format!("entwine-ops-rescan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    state.defaults.library_location = root.clone();
    let core = |app: &str, version: &str| root.join(app).join(VERSIONS).join(version).join(CORE);
    for (app, version, file) in [("Foo", "1.0", "Foo-1.0.AppImage"), ("Bar", "1.0", "bar.AppImage")] {
        std::fs::create_dir_all(core(app, version)).unwrap();
        std::fs::write(core(app, version).join(file), "").unwrap();
    }

    let scanned = rescan(&mut state, false, crate::update_log::Origin::CommandLine);
    assert!(scanned.notes.is_empty(), "{:?}", scanned.notes);
    assert_eq!(scanned.missing, [("Foo".to_string(), "2.0".to_string())]);
    assert_eq!(state.app("Foo").unwrap().versions.iter().map(|v| v.missing).collect::<Vec<_>>(), [false, true]);
    assert_eq!(scanned.unknown, [Unknown { app: "Bar".into(), version: "1.0".into(), file: "bar.AppImage".into() }]);
    std::fs::remove_dir_all(&root).unwrap();
}

/// A script with a `storage` folder beside it, and a library to add it
/// to, in a temporary folder of their own (`name`).
fn script_and_library(name: &str) -> (PathBuf, PathBuf, State) {
    let root = std::env::temp_dir().join(format!("entwine-ops-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let script = root.join("download/tool.sh");
    std::fs::create_dir_all(root.join("download/storage")).unwrap();
    std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = library(&[]);
    state.defaults.library_location = root.join("library");
    (root, script, state)
}

#[test]
fn planning_an_addition() {
    let (root, script, mut state) = script_and_library("plan");
    let storage = root.join("download/storage");
    let plan = plan_add(&state, std::slice::from_ref(&script), AddChoices::default()).unwrap();
    assert_eq!(plan.plan.outcome, Outcome::NewApp);
    assert_eq!(plan.items.len(), 1, "only what's given");

    // What's given with it goes beside it, in the version.
    let both = [script.clone(), storage.clone()];
    let choices = || AddChoices { name: Some("Tool".into()), ..Default::default() };
    let plan = plan_add(&state, &both, choices()).unwrap();
    assert_eq!(plan.plan.entry.name, "Tool");
    let to: Vec<PathBuf> = plan.items.iter().map(|item| item.to.clone()).collect();
    assert_eq!(to, [plan.plan.core_folder().join("tool.sh"), plan.plan.core_folder().join("storage")]);
    assert_eq!(plan.plan.entry.run_in, RunIn::Home, "nothing says it looks for them where it's started");
    let alone = plan_add(&state, std::slice::from_ref(&script), AddChoices::default()).unwrap();
    assert_eq!(alone.plan.entry.run_in, RunIn::Home);
    // A script that uses what came with it by a relative path: in its
    // version's folder; not one that goes to its own folder first.
    for (text, run_in) in [
        ("#!/bin/sh\nexec ./storage/server\n", RunIn::Version),
        ("#!/bin/sh\nls storage/db\n", RunIn::Version),
        ("#!/bin/sh\ncd \"$(dirname \"$0\")\"\nexec ./storage/server\n", RunIn::Home),
        ("#!/bin/sh\nexec /opt/storage/server\n", RunIn::Home),
    ] {
        std::fs::write(&script, text).unwrap();
        assert_eq!(plan_add(&state, &both, choices()).unwrap().plan.entry.run_in, run_in, "{text}");
    }
    std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();

    let wrong = AddChoices { program: Some("nope".into()), ..Default::default() };
    assert!(plan_add(&state, &both, wrong).err().unwrap().contains("there's: tool.sh"));
    assert!(plan_add(&state, std::slice::from_ref(&storage), AddChoices::default()).err().unwrap().contains("no program"));

    state.apps.push(sample("Tool", &["1.0"]));
    assert!(plan_add(&state, &both, choices()).err().unwrap().contains("already in the library"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_recipe_from_a_feed_is_known_by_its_sha512() {
    let (root, script, state) = script_and_library("feed-recipe");
    let feed = "https://example.com/tool/latest-linux.yml";
    let mut recipe = crate::recipe::Recipe::parse(&format!(r#"{{ "name": "Tool", "sourceUrl": "{feed}" }}"#)).unwrap();
    recipe.release = Some(Release {
        version: "3.0".into(),
        published: String::new(),
        page: None,
        file_name: "tool.sh".into(),
        url: String::new(),
        size: 0,
        asset_id: None,
        sha512: Some("def".into()),
        sha1: None,
        sha256: Some("abc".into()),
    });
    let choices = AddChoices { recipe: Some(Rc::new(recipe)), ..Default::default() };
    let plan = plan_add(&state, std::slice::from_ref(&script), choices).unwrap().plan;
    assert_eq!(plan.entry.source_url.as_deref(), Some(feed));
    assert_eq!(plan.entry.asset_pattern, None, "the feed says which file");
    assert_eq!((plan.version().sha256.as_deref(), plan.version().sha512.as_deref()), (Some("abc"), Some("def")), "known to update checks");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn planning_an_addition_from_a_recipe() {
    let (root, script, state) = script_and_library("recipe");
    let mut recipe = crate::recipe::Recipe::parse(
        r#"{ "name": "Tool Kit", "sourceUrl": "https://github.com/someone/tool", "runIn": "data",
             "launchOptions": "--fast", "iconUrl": "https://example.com/icon.png", "desktopEntry": true }"#,
    )
    .unwrap();
    recipe.release = Some(Release {
        version: "2.1".into(),
        published: String::new(),
        page: None,
        file_name: "tool.sh".into(),
        url: String::new(),
        size: 0,
        asset_id: Some(7),
        sha512: None,
        sha1: None,
        sha256: Some("abc".into()),
    });
    let recipe = Rc::new(recipe);
    let choices = || AddChoices { recipe: Some(recipe.clone()), ..Default::default() };
    let plan = plan_add(&state, std::slice::from_ref(&script), choices()).unwrap().plan;
    assert_eq!(plan.entry.name, "Tool Kit");
    assert_eq!(plan.version().version_name, "2.1", "versioned like its release");
    assert_eq!((plan.entry.run_in, plan.entry.launch_options.as_str()), (RunIn::Data, "--fast"));
    assert_eq!(plan.entry.source_url.as_deref(), Some("https://github.com/someone/tool"));
    assert_eq!((plan.version().sha256.as_deref(), plan.version().asset_id), (Some("abc"), Some(7)), "known to update checks");
    assert_eq!(plan.entry.icon_url, None, "only an icon that was fetched is remembered");
    assert_eq!(plan.version().sha512, None);
    assert!(plan.entry.desktop_entry, "as the recipe says, though a script starts without one");

    let fetched = Rc::new(crate::recipe::Recipe { icon: Some(Ok(vec![1])), ..(*recipe).clone() });
    let chosen = AddChoices { name: Some("Mine".into()), version: Some("2.1-beta".into()), recipe: Some(fetched), ..Default::default() };
    let plan = plan_add(&state, std::slice::from_ref(&script), chosen).unwrap().plan;
    assert_eq!((plan.entry.name.as_str(), plan.version().version_name.as_str()), ("Mine", "2.1-beta"), "what's chosen comes first");
    assert_eq!(plan.entry.icon_url.as_deref(), Some("https://example.com/icon.png"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_new_app_can_have_a_folder_of_its_own() {
    let (root, script, state) = script_and_library("own-folder");
    let own = root.join("drive");
    let choices = |folder: &Path| AddChoices { folder: Some(folder.to_path_buf()), ..Default::default() };
    let plan = |folder: &Path| plan_add(&state, std::slice::from_ref(&script), choices(folder));
    assert!(plan(&own).err().unwrap().contains("isn't there"));
    std::fs::create_dir_all(&own).unwrap();
    let planned = plan(&own).unwrap().plan;
    assert!(planned.core_folder().starts_with(&own), "{}", planned.core_folder().display());
    assert_eq!(planned.entry.overrides.library_location.as_deref(), Some(own.as_path()));
    let planned = plan(&state.defaults.library_location).unwrap().plan;
    assert_eq!(planned.entry.overrides.library_location, None, "the library folder is just the library folder");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn installing_an_addition() {
    let (root, script, state) = script_and_library("install");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    let choices = AddChoices { version: Some("1.0".into()), action: Some(AddAction::Move), ..Default::default() };
    let paths = [script.clone(), root.join("download/storage")];
    let AddPlan { addition, info, plan, items, action } = plan_add(&store.state.borrow(), &paths, choices).unwrap();
    let installing = install(&store, &info, plan, &items, action, |_| {});
    let Installed { outcome, done, .. } = glib::MainContext::new().block_on(installing).unwrap();
    addition.tidy_up(action);
    assert_eq!(outcome, Outcome::NewApp, "{}", done.message);
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    assert_eq!(store.installing.get(), 0);

    let app = root.join("library/tool");
    assert!(app.join("versions/1.0/core/tool.sh").is_file());
    assert!(app.join("versions/1.0/core/storage").is_dir());
    assert!(!script.exists(), "moved");
    assert!(root.join("download").is_dir(), "only what was given");
    let state = store.state.borrow();
    assert_eq!(state.app("tool").unwrap().active().unwrap().version_name, "1.0");
    drop(state);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_appimage_can_be_unpacked_to_run_without_fuse() {
    let (root, script, state) = script_and_library("unpack");
    // (Its `.desktop` file's name is its app ID.)
    let appimage_of = |id: &str, version: &str| {
        let path = root.join(format!("download/App-{version}-x86_64.AppImage"));
        let desktop = format!("{id}.desktop");
        let files: &[(&str, &[u8], u16)] = &[("AppRun", b"#!/bin/sh\necho \"$APPDIR\"\n", 0o755), (&desktop, b"[Desktop Entry]\nName=App\n", 0o644)];
        crate::appimage::write_fake(&path, b"", files, &[]);
        path
    };
    let appimage = |version: &str| appimage_of("app", version);
    fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    let add = |path: &Path, choices: AddChoices| {
        let AddPlan { addition, info, plan, items, action } = plan_add(&store.state.borrow(), &[path.to_path_buf()], choices).unwrap();
        let Installed { outcome, done, .. } = wait(install(&store, &info, plan, &items, action, |_| {})).unwrap();
        addition.tidy_up(action);
        assert!(done.problems.is_empty(), "{:?}", done.problems);
        outcome
    };

    // Unpacked, it's run by its AppRun, told where it is.
    let first = appimage("1.0");
    let choices = AddChoices { name: Some("App".into()), unpack: Some(true), action: Some(AddAction::Copy), ..Default::default() };
    assert_eq!(add(&first, choices), Outcome::NewApp);
    let core = root.join("library/App/versions/1.0/core");
    assert!(core.join("app.desktop").is_file());
    assert!(!core.join(format!(".unpacking{}", files::PARTIAL)).exists(), "nothing left half-done");
    assert!(first.is_file(), "copied: the AppImage is kept");
    {
        let state = store.state.borrow();
        let app = state.app("App").unwrap();
        assert!(app.unpack, "and so are its new versions");
        assert_eq!(app.asset_pattern.as_deref(), Some("App-*-x86_64.AppImage"), "its releases are AppImages still");
        let version = app.active().unwrap();
        assert!(version.unpacked);
        assert_eq!(version.file_name, crate::appimage::APP_RUN);
        let (command, _) = launch_command(&state, app, &[]).unwrap();
        let output = std::process::Command::new(&command[0]).args(&command[1..]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), core.display().to_string());
    }

    // A new version follows it, and moved, the AppImage goes.
    let second = appimage("2.0");
    let to_app = || AddChoices { target: Target::VersionOf("App".into()), action: Some(AddAction::Move), ..Default::default() };
    assert_eq!(add(&second, to_app()), Outcome::Active);
    assert!(root.join("library/App/versions/2.0/core/AppRun").is_file());
    assert!(!second.exists(), "moved: deleted once it's unpacked");

    // Only an AppImage on its own can be.
    let with_files = [script.clone(), first.clone()];
    let unpacking = || AddChoices { unpack: Some(true), ..Default::default() };
    assert!(plan_add(&store.state.borrow(), &with_files, unpacking()).err().unwrap().contains("on its own"));
    assert!(plan_add(&store.state.borrow(), std::slice::from_ref(&script), unpacking()).err().unwrap().contains("on its own"));

    // One added as it is is unpacked once its app's are.
    let third = appimage_of("other", "3.0");
    let choices = AddChoices { name: Some("Other".into()), unpack: Some(false), ..Default::default() };
    assert_eq!(add(&third, choices), Outcome::NewApp);
    assert!(!store.state.borrow().app("Other").unwrap().versions[0].unpacked);
    set(&mut store.state.borrow_mut(), Some("Other"), Setting::Unpack(true)).unwrap();
    let done = wait(unpack_versions(&store, "Other", |_| {})).unwrap();
    assert_eq!(done.message, "Unpacked 3.0 of “Other”");
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    let other = root.join("library/Other/versions/3.0/core");
    assert!(other.join("AppRun").is_file() && !other.join("App-3.0-x86_64.AppImage").exists());
    let version = store.state.borrow().app("Other").unwrap().versions[0].clone();
    assert!(version.unpacked && version.file_name == "AppRun");
    assert_eq!(wait(unpack_versions(&store, "Other", |_| {})).unwrap().message, "No version of “Other” needed unpacking");
    assert_eq!(store.installing.get(), 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_app_that_updated_itself_is_put_right() {
    let (root, _, state) = script_and_library("changes");
    // An AppImage that says its version (as its `.desktop` file does).
    let appimage = |path: &Path, version: &str, minutes_ago: u64| {
        let desktop = format!("[Desktop Entry]\nName=App\nX-AppImage-Version={version}\n");
        crate::appimage::write_fake(path, b"", &[("AppRun", b"#!/bin/sh\n", 0o755), ("app.desktop", desktop.as_bytes(), 0o644)], &[]);
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(minutes_ago * 60);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(when).unwrap();
    };
    let download = root.join("download/App.AppImage");
    appimage(&download, "1.0", 60);
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    let AddPlan { info, plan, items, action, .. } = plan_add(&store.state.borrow(), std::slice::from_ref(&download), AddChoices::default()).unwrap();
    glib::MainContext::new().block_on(install(&store, &info, plan, &items, action, |_| {})).unwrap();
    let mut state = store.state.borrow_mut();
    state.pin_version("App", Some("1.0"));
    let versions = root.join("library/App/versions");
    let entry = |state: &State| state.app("App").unwrap().versions[0].clone();
    assert!(entry(&state).modified.is_some(), "noted as it's installed");
    assert!(check_changes(&mut state, None, crate::update_log::Origin::Window).notes().is_empty(), "nothing's changed");

    // It replaced its own file: not looked at until it's left alone a while...
    appimage(&versions.join("1.0/core/App.AppImage"), "2.0", 0);
    assert!(check_changes(&mut state, None, crate::update_log::Origin::Window).notes().is_empty());
    // ...then it's the version it says it is now, and so is its folder.
    appimage(&versions.join("1.0/core/App.AppImage"), "2.0", 1);
    assert_eq!(
        check_changes(&mut state, None, crate::update_log::Origin::Window).notes(),
        ["“App” updated itself: its version 1.0 is 2.0 now. Auto update is off for it now, so Entwine and it don't both update it"]
    );
    assert!(versions.join("2.0/core/App.AppImage").is_file() && !versions.join("1.0").exists());
    let now = entry(&state);
    assert_eq!((now.version_name.as_str(), now.sha256.as_deref()), ("2.0", None));
    assert_eq!(state.app("App").unwrap().pinned_version.as_deref(), Some("2.0"), "the pin stays on the file that's there");
    assert!(check_changes(&mut state, None, crate::update_log::Origin::Window).notes().is_empty(), "once");
    // Entwine leaves its updates to it, and its update log says why.
    assert_eq!(state.app("App").unwrap().overrides.auto_update, Some(AutoUpdate::Off));
    let logged = crate::update_log::read();
    let last = logged.last().unwrap();
    assert_eq!(last.kind, crate::update_log::Kind::UpdatedItself);
    assert_eq!(
        last.summary(),
        "Updated itself to 2.0 (was 1.0); Auto update is off for it now, so Entwine and it don't both update it"
    );

    // Turned on again, that's the user's choice, left as it is: it's said how
    // to keep the app from updating itself instead.
    set(&mut state, Some("App"), Setting::AutoUpdate(Some(AutoUpdate::Daily))).unwrap();
    appimage(&versions.join("2.0/core/App.AppImage"), "2.5", 2);
    let checked = check_changes(&mut state, None, crate::update_log::Origin::Background);
    assert_eq!(checked.noticed[0].title(), "App updated itself to 2.5", "a notification's, for the timer");
    assert_eq!(crate::update_log::read().last().unwrap().origin, crate::update_log::Origin::Background);
    let notes = checked.notes();
    assert!(
        notes[0].ends_with("Its Auto update is on, though: to keep it from updating itself, turn off its own updates, in its settings, or turn on Unpack"),
        "{notes:?}"
    );
    assert_eq!(state.app("App").unwrap().overrides.auto_update, Some(AutoUpdate::Daily));

    // It put a new AppImage beside its own, and deleted that.
    std::fs::remove_file(versions.join("2.5/core/App.AppImage")).unwrap();
    appimage(&versions.join("2.5/core/App-3.0.AppImage"), "3.0", 1);
    let scanned = rescan(&mut state, false, crate::update_log::Origin::CommandLine);
    assert!(scanned.notes.iter().any(|note| note.starts_with("“App” updated itself: its version 2.5 is 3.0 now")), "{:?}", scanned.notes);
    assert!(scanned.missing.is_empty(), "found again");
    let now = entry(&state);
    assert_eq!((now.version_name.as_str(), now.file_name.as_str(), now.missing), ("3.0", "App-3.0.AppImage", false));

    // Added before Entwine looked: noted as it is, if it's still the size it was.
    state.app_mut("App").unwrap().versions[0].modified = None;
    assert!(check_changes(&mut state, None, crate::update_log::Origin::Window).notes().is_empty());
    assert!(entry(&state).modified.is_some());
    drop(state);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn entwine_installs_itself_in_its_library() {
    let (root, _, state) = script_and_library("own");
    let _ = std::fs::remove_dir_all(crate::desktop_entry::applications_folder());
    let library = state.defaults.library_location.clone();
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    assert_eq!(install_offer(&store.state.borrow()), Some(Offer::Install));

    // Its library folder can be another, while there's nothing in it.
    let elsewhere = root.join("apps");
    assert!(install_folder_problem(&store.state.borrow(), &elsewhere).unwrap().contains("isn't there"));
    std::fs::create_dir_all(&elsewhere).unwrap();
    assert_eq!(install_folder_problem(&store.state.borrow(), &elsewhere), None);
    assert_eq!(install_folder_problem(&store.state.borrow(), &library), None, "the one it has");

    // (The running program, here, is this test's.)
    let done = glib::MainContext::new().block_on(install_self(&store, Some(elsewhere.clone()), |_| {})).unwrap();
    assert!(done.message.starts_with(&format!("Installed Entwine {VERSION} in ")), "{}", done.message);
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    let state = store.state.borrow();
    assert_eq!(state.defaults.library_location, elsewhere);
    let app = crate::system::own_app(&state).unwrap();
    assert_eq!((app.name.as_str(), app.active().unwrap().version_name.as_str()), ("Entwine", VERSION));
    assert!(app.desktop_entry);
    // Updated from its releases.
    assert_eq!(app.source_url.as_deref(), Some("https://github.com/sabercoy/entwine"));
    assert_eq!(app.asset_pattern, Some(format!("entwine-*-{}.tar.gz", std::env::consts::ARCH)));
    assert!(releases::Source::of(app).is_ok());
    let version_folder = state.version_folder("Entwine", VERSION).unwrap();
    assert!(version_folder.join("core").join(std::env::current_exe().unwrap().file_name().unwrap()).is_file());
    // Its icon, built in: the app's, so its updates (programs, with no icon
    // of their own) show it too.
    assert_eq!(std::fs::read(files::find_icon(&state.app_folder("Entwine").unwrap()).unwrap()).unwrap(), ICON);
    assert_eq!(files::find_version_icon(&version_folder), None);
    // Its launcher entry is named for its app ID: what its window is matched to.
    let entry = std::fs::read_to_string(crate::desktop_entry::applications_folder().join("dev.sabercoy.Entwine.desktop")).unwrap();
    assert!(entry.contains("Name=Entwine"), "{entry}");
    // The timer and the link run the installed one now.
    assert_eq!(crate::system::own_program(&state).unwrap(), state.version_file("Entwine", app.active().unwrap()).unwrap());

    // Installed, there's nothing to offer, unless it's a newer version.
    assert_eq!(install_offer(&state), None);
    assert!(glib::MainContext::new().block_on(install_self(&store, None, |_| {})).is_err());
    drop(state);
    store.state.borrow_mut().app_mut("Entwine").unwrap().versions[0].version_name = "0.0.1".into();
    assert_eq!(install_offer(&store.state.borrow()), Some(Offer::NewVersion { app: "Entwine".into() }));
    assert!(install_folder_problem(&store.state.borrow(), &root).unwrap().contains("move it in Preferences"), "it has an app");
    let _ = std::fs::remove_dir_all(crate::desktop_entry::applications_folder());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn settings() {
    let mut state = library(&[("Foo", &["1.0", "2.0", "3.0"])]);
    state.defaults.version_limit = VersionLimit::Keep(5);
    assert!(set(&mut state, None, Setting::VersionLimit(Some(VersionLimit::Keep(2)))).is_err(), "Foo has 3");
    set(&mut state, None, Setting::VersionLimit(Some(VersionLimit::Keep(4)))).unwrap();
    assert!(set(&mut state, Some("Foo"), Setting::VersionLimit(Some(VersionLimit::Keep(2)))).is_err());
    set(&mut state, Some("Foo"), Setting::VersionLimit(Some(VersionLimit::Unlimited))).unwrap();
    assert_eq!(state.app("Foo").unwrap().overrides.version_limit, Some(VersionLimit::Unlimited));
    set(&mut state, Some("Foo"), Setting::VersionLimit(None)).unwrap();
    assert_eq!(state.app("Foo").unwrap().overrides.version_limit, None);

    assert!(set(&mut state, None, Setting::AutoUpdate(None)).is_err(), "the library's is the default");
    assert!(set(&mut state, None, Setting::RunIn(RunIn::Data)).is_err(), "an app's");
    assert!(set(&mut state, Some("Foo"), Setting::LibraryLayout(LibraryLayout::Grid)).is_err(), "the library's");
    assert!(set(&mut state, Some("Foo"), Setting::LaunchOptions("\"unclosed".into())).is_err());
    set(&mut state, Some("Foo"), Setting::Source(Some("https://github.com/owner/repo/releases".into()))).unwrap();
    assert_eq!(state.app("Foo").unwrap().source_url.as_deref(), Some("https://github.com/owner/repo"));
    set(&mut state, None, Setting::AddAction(AddAction::Move)).unwrap();
    assert_eq!(state.add_action, AddAction::Move);
}

#[test]
fn launching_needs_a_version_that_is_there() {
    let mut state = library(&[("Foo", &["1.0"])]);
    let (command, folder) = launch_command(&state, state.app("Foo").unwrap(), &[]).unwrap();
    assert!(command[0].to_string_lossy().ends_with("Foo/versions/1.0/core/Foo-1.0.AppImage"), "{command:?}");
    assert_eq!(folder, glib::home_dir());
    state.app_mut("Foo").unwrap().versions[0].missing = true;
    assert!(launch_command(&state, state.app("Foo").unwrap(), &[]).is_err());
}

#[test]
fn moving_an_app_and_the_library() {
    let (root, script, state) = script_and_library("move");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    let plan = plan_add(&store.state.borrow(), std::slice::from_ref(&script), AddChoices { version: Some("1.0".into()), ..Default::default() }).unwrap();
    let context = glib::MainContext::new();
    context.block_on(install(&store, &plan.info, plan.plan, &plan.items, plan.action, |_| {})).unwrap();

    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let names = ["tool".to_string()];
    assert!(check_move(&store, &names, &root.join("not-there")).is_err());
    assert!(check_move(&store, &names, &root.join("library/tool/data")).is_err(), "not into itself");
    check_move(&store, &names, &elsewhere).unwrap();
    store.running.borrow_mut().push("tool".into());
    assert!(check_move(&store, &names, &elsewhere).err().unwrap().why.contains("running"));
    store.running.borrow_mut().clear();

    let cancel = gio::Cancellable::new();
    context.block_on(move_app(&store, "tool", &elsewhere, |_| {}, &cancel)).ok().unwrap();
    assert!(elsewhere.join("tool/versions/1.0/core/tool.sh").is_file());
    assert_eq!(store.state.borrow().location_of("tool"), elsewhere);

    // Moving the library leaves apps kept elsewhere where they are.
    let library = root.join("library2");
    std::fs::create_dir_all(&library).unwrap();
    context.block_on(move_library(&store, &library, |_| {}, &cancel)).unwrap();
    assert_eq!(store.state.borrow().defaults.library_location, library);
    assert_eq!(store.state.borrow().location_of("tool"), elsewhere);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn due_by_auto_update() {
    let mut state = library(&[("Foo", &["1.0"]), ("Bar", &["1.0"])]);
    state.app_mut("Foo").unwrap().source_url = Some("https://github.com/owner/foo".into());
    let due = |state: &State, name: &str| due(state, state.app(name).unwrap()) == Due::Yes;
    assert!(due(&state, "Foo"), "never checked");
    assert!(!due(&state, "Bar"), "can't be checked: no source");

    let ago = |hours: i64| glib::DateTime::now_local().unwrap().add_hours(-hours as i32).unwrap().format_iso8601().unwrap().to_string();
    state.app_mut("Foo").unwrap().last_checked = Some(ago(2));
    assert!(!due(&state, "Foo"), "daily, by default");
    state.app_mut("Foo").unwrap().overrides.auto_update = Some(AutoUpdate::Hourly);
    assert!(due(&state, "Foo"));
    state.app_mut("Foo").unwrap().last_checked = Some(state::timestamp_now());
    assert!(!due(&state, "Foo"), "just checked");
    state.app_mut("Foo").unwrap().overrides.auto_update = None;
    state.app_mut("Foo").unwrap().last_checked = Some(ago(24));
    assert!(due(&state, "Foo"), "a day ago");
    // Not while GitHub's limit on checks holds, for an app released there.
    let limit = state::file_path().with_file_name("github-limit");
    std::fs::create_dir_all(limit.parent().unwrap()).unwrap();
    std::fs::write(&limit, (glib::real_time() / 1_000_000 + 600).to_string()).unwrap();
    assert!(matches!(super::due(&state, state.app("Foo").unwrap()), Due::Skip(why) if why.contains("GitHub's limit")));
    state.app_mut("Foo").unwrap().source_url = Some("https://codeberg.org/owner/foo".into());
    assert!(due(&state, "Foo"), "Codeberg's another site");
    std::fs::remove_file(&limit).unwrap();
    state.defaults.auto_update = AutoUpdate::Off;
    assert!(!due(&state, "Foo"), "Auto update off");
}

#[test]
fn a_refusal_says_what_to_do_where_it_was_tried() {
    let belongs = Outcome::BelongsTo { app: "Foo".into() };
    let window = refused(&belongs, "Bar", "2.0", Some(Via::Window)).unwrap();
    assert!(window.starts_with("“Foo” is already in the library") && window.contains("drop it on the page of “Foo”"), "{window}");
    let command_line = refused(&belongs, "Bar", "2.0", Some(Via::CommandLine)).unwrap();
    assert!(command_line.contains("--to \"Foo\""), "{command_line}");
    assert_eq!(refused(&belongs, "Bar", "2.0", None).unwrap(), "“Foo” is already in the library, and this is a version of it");
    assert_eq!(refused(&Outcome::Active, "Foo", "2.0", Some(Via::Window)), None, "not refused");
}

/// A `.tar.gz` of `files` (name, content) in a folder named `top`: those
/// starting `#!` runnable.
fn tar_gz(path: &Path, top: &str, files: &[(&str, &str)]) {
    let gz = flate2::write::GzEncoder::new(std::fs::File::create(path).unwrap(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_mode(if content.starts_with("#!") { 0o755 } else { 0o644 });
        header.set_size(content.len() as u64);
        tar.append_data(&mut header, format!("{top}/{name}"), content.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

#[test]
fn adding_and_updating_from_archives() {
    let (root, _, state) = script_and_library("archive");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }
    let archive = root.join("download/Tool-1.0-linux.tar.gz");
    tar_gz(&archive, "Tool-1.0", &[("tool", "#!/bin/sh\necho one\n"), ("assets/data", "one")]);
    let addition = wait(addition_for(std::slice::from_ref(&archive), |_| {})).unwrap();
    let choices = AddChoices { action: Some(AddAction::Copy), ..Default::default() };
    let AddPlan { addition, info, plan, items, action } = plan_addition(&store.state.borrow(), addition, choices).unwrap();
    assert_eq!((plan.entry.name.as_str(), plan.version().version_name.as_str()), ("Tool", "1.0"), "named like the archive");
    assert_eq!(plan.version().file_name, "tool");
    assert_eq!(plan.entry.asset_pattern.as_deref(), Some("Tool-*-linux.tar.gz"), "its releases' files are named like it");
    assert_eq!(plan.entry.run_in, RunIn::Home, "it came with files, but nothing says it looks for them where it's started");
    assert!(plan.version().sha256.is_some(), "the archive's, so its release is known");
    let installed = wait(install(&store, &info, plan, &items, addition.moves_files(action), |_| {})).unwrap();
    assert_eq!(installed.outcome, Outcome::NewApp, "{}", installed.done.message);
    addition.tidy_up(action);
    let core = |version: &str| store.state.borrow().core_folder("Tool", version).unwrap();
    assert_eq!(std::fs::read_to_string(core("1.0").join("assets/data")).unwrap(), "one");
    assert!(archive.is_file(), "kept, as it was copied");
    assert!(!addition.paths[0].exists(), "what it was unpacked into is gone");

    // Its next release, an archive too: the same program, and its files.
    store.state.borrow_mut().app_mut("Tool").unwrap().source_url = Some("https://github.com/owner/tool".into());
    let next = root.join("Tool-2.0-linux.tar.gz");
    tar_gz(&next, "Tool-2.0", &[("tool", "#!/bin/sh\necho two\n"), ("assets/data", "two")]);
    let release = Release {
        version: "2.0".into(),
        published: String::new(),
        page: None,
        file_name: "Tool-2.0-linux.tar.gz".into(),
        url: String::new(),
        size: 0,
        asset_id: Some(8),
        sha512: None,
        sha1: None,
        sha256: None,
    };
    let updated = wait(install_file(&store, "Tool", &release, crate::update_log::Origin::CommandLine, &next)).unwrap();
    assert_eq!(updated.outcome, Outcome::Active, "{}", updated.done.message);
    assert_eq!(std::fs::read_to_string(core("2.0").join("assets/data")).unwrap(), "two");
    assert!(core("2.0").join("tool").is_file());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_update_from_a_feed_is_checked_by_its_sha512_and_unpacked() {
    use crate::update_log::Origin;
    let (root, _, state) = script_and_library("feed-update");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }
    let appimage = |name: &str| {
        let path = root.join(name);
        crate::appimage::write_fake(&path, b"", &[("AppRun", b"#!/bin/sh\n", 0o755)], &[]);
        path
    };
    let first = appimage("App-1.0.AppImage");
    let feed = "https://example.com/app/latest-linux.yml";
    let choices = AddChoices { name: Some("App".into()), version: Some("1.0".into()), source_url: Some(feed.into()), unpack: Some(true), ..Default::default() };
    let AddPlan { info, plan, items, action, .. } = plan_add(&store.state.borrow(), &[first], choices).unwrap();
    assert_eq!(plan.entry.asset_pattern, None, "a feed says which file is its AppImage");
    wait(install(&store, &info, plan, &items, action, |_| {})).map(|_| ()).unwrap();
    assert!(releases::Source::of(store.state.borrow().app("App").unwrap()).is_ok(), "its feed can be checked");

    let download = appimage("App-2.0.AppImage");
    let sha512 = wait(files::checksum(&download, glib::ChecksumType::Sha512)).unwrap();
    let release = |sha512: &str| Release {
        version: "2.0".into(),
        published: String::new(),
        page: None,
        file_name: "App-2.0.AppImage".into(),
        url: String::new(),
        size: 1,
        asset_id: None,
        sha256: None,
        sha512: Some(sha512.into()),
        sha1: None,
    };
    // Not the file the feed says: refused.
    let damaged = wait(install_file(&store, "App", &release(&"0".repeat(128)), Origin::Window, &download));
    assert!(damaged.err().unwrap().contains("damaged"));
    // The file it says: in, unpacked as the app's AppImages are, and known by its SHA-512.
    wait(install_file(&store, "App", &release(&sha512), Origin::Window, &download)).map(|_| ()).unwrap();
    let state = store.state.borrow();
    let version = state.app("App").unwrap().active().unwrap();
    assert_eq!((version.version_name.as_str(), version.unpacked, version.sha512.as_deref()), ("2.0", true, Some(sha512.as_str())));
    assert_eq!(releases::decide(release(&sha512), state.app("App").unwrap()), Found::UpToDate("2.0".into()));
    drop(state);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_update_from_a_zsync_file_is_known_by_its_sha1_and_versioned_by_its_file() {
    use crate::update_log::Origin;
    let (root, _, state) = script_and_library("zsync-update");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }
    // AppImages that say their version (`X-AppImage-Version`), as the
    // update's version comes from the file.
    // (Its app ID is its `.desktop` file's name: `app`, unless it's renamed.)
    let renamed_appimage = |name: &str, version: Option<&str>, id: &str| {
        let path = root.join(name);
        let desktop = format!("[Desktop Entry]\nType=Application\nName=App\n{}", version.map(|v| format!("X-AppImage-Version={v}\n")).unwrap_or_default());
        let entry = format!("{id}.desktop");
        crate::appimage::write_fake(&path, b"", &[("AppRun", b"#!/bin/sh\n", 0o755), (entry.as_str(), desktop.as_bytes(), 0o644)], &[]);
        path
    };
    let appimage = |name: &str, version: Option<&str>| renamed_appimage(name, version, "app");
    let sha1 = |path: &Path| wait(files::checksum(path, glib::ChecksumType::Sha1)).unwrap();
    let release = |sha1: &str| Release {
        version: String::new(),
        published: "2026-12-01T10:00:00Z".into(),
        page: None,
        file_name: "App-x86_64.AppImage".into(),
        url: String::new(),
        size: 1,
        asset_id: None,
        sha256: None,
        sha512: None,
        sha1: Some(sha1.into()),
    };

    // Added unpacked: its SHA-1 is worked out first, while it's an AppImage.
    let first = appimage("App-1.0.AppImage", Some("1.0"));
    let first_sha1 = sha1(&first); // (Moved in, as an update's download is.)
    let zsync = "https://example.com/app/App-x86_64.AppImage.zsync";
    let choices = AddChoices { name: Some("App".into()), source_url: Some(zsync.into()), unpack: Some(true), ..Default::default() };
    let AddPlan { info, plan, items, action, .. } = plan_add(&store.state.borrow(), std::slice::from_ref(&first), choices).unwrap();
    assert_eq!(plan.entry.asset_pattern, None, "a zsync file says which file is its AppImage");
    wait(install(&store, &info, plan, &items, action, |_| {})).map(|_| ()).unwrap();
    let app = || store.state.borrow().app("App").unwrap().clone();
    assert!(releases::Source::of(&app()).is_ok(), "its zsync file can be checked");
    assert_eq!((app().versions[0].unpacked, app().versions[0].sha1.clone()), (true, Some(first_sha1.clone())));
    assert_eq!(releases::decide(release(&first_sha1), &app()), Found::UpToDate("1.0".into()), "the same file");

    // Another file: an update, though the zsync file doesn't say its version.
    let second = appimage("App-2.0.AppImage", Some("2.0"));
    let second_sha1 = sha1(&second);
    assert!(matches!(releases::decide(release(&second_sha1), &app()), Found::Newer(_)));
    let damaged = wait(install_file(&store, "App", &release(&"0".repeat(40)), Origin::Window, &second));
    assert!(damaged.err().unwrap().contains("damaged"), "not the file it says");
    let updated = wait(install_file(&store, "App", &release(&second_sha1), Origin::Window, &second)).unwrap();
    assert_eq!(updated.version, "2.0", "the file says");
    assert_eq!(app().active().unwrap().sha1, Some(second_sha1.clone()));
    assert_eq!(releases::decide(release(&second_sha1), &app()), Found::UpToDate("2.0".into()));

    // Rolled back (pinned): its latest file is still known, not fetched again.
    pin(&mut store.state.borrow_mut(), "App", Some("1.0")).unwrap();
    assert_eq!(releases::decide(release(&second_sha1), &app()), Found::UpToDate("2.0".into()));
    pin(&mut store.state.borrow_mut(), "App", None).unwrap();

    // The source has an older file: not installed, and not downloaded again.
    let older = appimage("App-0.9.AppImage", Some("0.9"));
    let older_sha1 = sha1(&older);
    let passed = wait(install_file(&store, "App", &release(&older_sha1), Origin::Window, &older)).unwrap();
    assert!(matches!(passed.outcome, Outcome::AlreadyKnown) && passed.done.message.contains("older than 2.0"), "{}", passed.done.message);
    assert_eq!(app().versions.len(), 2);
    assert_eq!(releases::decide(release(&older_sha1), &app()), Found::UpToDate("2.0".into()));

    // A file that doesn't say its version: named as an added one is.
    let plain = appimage("App.AppImage", None);
    let updated = wait(install_file(&store, "App", &release(&sha1(&plain)), Origin::Window, &plain)).unwrap();
    assert!(updated.version.starts_with("unversioned-"), "{}", updated.version);

    // The publisher changed its app ID: still its app, from the one file its
    // zsync file names, and now known by the new ID.
    let renamed = renamed_appimage("App-3.0.AppImage", Some("3.0"), "org.example.App");
    let renamed_sha1 = sha1(&renamed);
    let mut github = app();
    github.source_url = Some("https://github.com/example/app".into());
    let info = inspect::inspect(&renamed).unwrap();
    store.state.borrow_mut().apps.push(crate::state::App { name: "Other".into(), ..github });
    assert!(matches!(store.state.borrow().plan_update(&info, "Other", None, true).unwrap().outcome, Outcome::DifferentApp { .. }), "a pattern's pick: refused");
    store.state.borrow_mut().apps.retain(|app| app.name != "Other");
    let updated = wait(install_file(&store, "App", &release(&renamed_sha1), Origin::Window, &renamed)).unwrap();
    assert_eq!(updated.version, "3.0");
    assert_eq!(app().app_id.as_deref(), Some("org.example.App"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_program_for_another_processor_is_added_with_a_warning() {
    let (root, _, state) = script_and_library("processor");
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    // A fake AppImage whose runtime says it's for `machine` (its ELF
    // header's `e_machine`, little-endian, at 18).
    let appimage = |name: &str, machine: u16| {
        let path = root.join(name);
        crate::appimage::write_fake(&path, b"", &[("AppRun", b"#!/bin/sh\n", 0o755)], &[]);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let (this, other) = match std::env::consts::ARCH {
        "aarch64" => (0xb7, 0x3e),
        _ => (0x3e, 0xb7),
    };
    let add = |path: &Path, name: &str| {
        let choices = AddChoices { name: Some(name.into()), ..Default::default() };
        let AddPlan { info, plan, items, action, .. } = plan_add(&store.state.borrow(), &[path.to_path_buf()], choices).unwrap();
        glib::MainContext::new().block_on(install(&store, &info, plan, &items, action, |_| {})).unwrap().done
    };
    let ours = add(&appimage("Ours.AppImage", this), "Ours");
    assert!(ours.problems.is_empty(), "{:?}", ours.problems);
    let theirs = add(&appimage("Theirs.AppImage", other), "Theirs");
    assert_eq!(theirs.problems.len(), 1, "added, with a warning");
    assert!(theirs.problems[0].starts_with("“Theirs”") && theirs.problems[0].contains("likely won't run here"), "{:?}", theirs.problems);
    let state = store.state.borrow();
    let file = state.version_file("Theirs", state.app("Theirs").unwrap().active().unwrap()).unwrap();
    assert!(crate::inspect::processor_warning(crate::inspect::processor_of(&file)).is_some(), "its page says so too");
    drop(state);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn updates_are_logged_and_a_failed_one_is_tried_again() {
    use crate::update_log::{self, Kind, Origin, Stage};
    let (root, script, state) = script_and_library("update-log");
    let _ = std::fs::remove_file(state::file_path().with_file_name("update-log.jsonl"));
    let store = Store { state: Rc::new(RefCell::new(state)), ..Default::default() };
    fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
        glib::MainContext::new().block_on(future)
    }

    let choices = AddChoices { version: Some("1.0".into()), ..Default::default() };
    let AddPlan { info, plan, items, action, .. } = plan_add(&store.state.borrow(), std::slice::from_ref(&script), choices).unwrap();
    wait(install(&store, &info, plan, &items, action, |_| {})).map(|_| ()).unwrap();
    {
        let mut state = store.state.borrow_mut();
        let app = state.app_mut("tool").unwrap();
        app.source_url = Some("https://github.com/owner/tool".into());
        app.last_checked = Some(state::timestamp_now());
    }
    let download = root.join("tool-2.0.sh");
    std::fs::write(&download, "#!/bin/sh\necho two\n").unwrap();
    let release = |sha256: Option<&str>| Release {
        version: "2.0".into(),
        published: String::new(),
        page: Some("https://github.com/owner/tool/releases/tag/2.0".into()),
        file_name: "tool-2.0.sh".into(),
        url: String::new(),
        size: 20,
        asset_id: Some(7),
        sha512: None,
        sha1: None,
        sha256: sha256.map(str::to_string),
    };
    let is_due = |store: &Store| {
        let state = store.state.borrow();
        due(&state, state.app("tool").unwrap())
    };
    assert_eq!(is_due(&store), Due::No, "just checked");

    // A damaged download: logged, and tried again though just checked.
    let result = wait(install_file(&store, "tool", &release(Some("wrong")), Origin::Background, &download)).map(|_| ());
    assert!(result.is_err());
    let failed = update_log::read().pop().unwrap();
    assert_eq!((failed.kind, failed.stage, failed.from.as_deref()), (Kind::Failed, Some(Stage::Checksum), Some("1.0")));
    assert!(update_log::is_new_failure("tool", Origin::Background));
    assert_eq!(is_due(&store), Due::Yes);

    // It works this time: logged, and back to its usual schedule.
    wait(install_file(&store, "tool", &release(None), Origin::Background, &download)).map(|_| ()).unwrap();
    let installed = update_log::read().pop().unwrap();
    assert_eq!((installed.kind, installed.from.as_deref(), installed.to.as_deref()), (Kind::Installed, Some("1.0"), Some("2.0")));
    assert!(installed.release_url.is_some());
    assert_eq!(is_due(&store), Due::No);

    // No room for a newer version: it's time, but skipped, with why.
    {
        let mut state = store.state.borrow_mut();
        state.pin_version("tool", Some("1.0"));
        let app = state.app_mut("tool").unwrap();
        app.overrides.version_limit = Some(VersionLimit::Keep(2));
        app.retry_update = true;
    }
    assert!(matches!(is_due(&store), Due::Skip(why) if why.contains("pinned")));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_icon_from_its_url_is_restored_until_another_is_chosen() {
    let root = std::env::temp_dir().join(format!("entwine-ops-icons-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut state = library(&[("Tool", &["1.0"]), ("Plain", &["1.0"]), ("Away", &["1.0"])]);
    state.defaults.library_location = root.join("library");
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#;
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("tool.svg"), svg).unwrap();
    let url = root.join("tool.svg").display().to_string();
    for name in ["Tool", "Plain"] {
        std::fs::create_dir_all(state.app_folder(name).unwrap()).unwrap();
    }
    state.app_mut("Tool").unwrap().icon_url = Some(url.clone());
    // Its folder isn't there (a drive that isn't connected, say): left alone.
    state.app_mut("Away").unwrap().icon_url = Some(url.clone());

    let lost: Vec<String> = lost_icons(&state).into_iter().map(|lost| lost.app).collect();
    assert_eq!(lost, ["Tool"], "only an app with an iconUrl, whose folder is there");
    let results = glib::MainContext::new().block_on(restore_icons(lost_icons(&state)));
    assert_eq!(results, [Ok(format!("Restored the icon of “Tool” from {url}"))]);
    let saved = files::find_icon(&state.app_folder("Tool").unwrap()).unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), svg);
    assert!(lost_icons(&state).is_empty(), "it's back");

    // Gone from where it came from: says why.
    files::remove_icon(&state.app_folder("Tool").unwrap()).unwrap();
    std::fs::remove_file(root.join("tool.svg")).unwrap();
    let results = glib::MainContext::new().block_on(restore_icons(lost_icons(&state)));
    assert!(results[0].as_ref().unwrap_err().starts_with("Couldn't restore the icon of “Tool”"), "{results:?}");

    // The user chose another: no longer restored from there.
    set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Own)).unwrap();
    assert_eq!(state.app("Tool").unwrap().icon_url, None);
    assert!(lost_icons(&state).iter().all(|lost| lost.app != "Tool"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_apps_icon_is_its_own_an_image_or_one_of_its_files() {
    let root = std::env::temp_dir().join(format!("entwine-ops-icon-choice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut state = library(&[("Tool", &["1.0", "2.0"])]);
    state.defaults.library_location = root.join("library");
    let svg = |colour: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" fill="{colour}"/>"#).into_bytes();
    // 1.0 has its icon; 2.0 has another at the same path; neither has an own one.
    for (version, colour) in [("1.0", "red"), ("2.0", "blue")] {
        let core = state.core_folder("Tool", version).unwrap();
        std::fs::create_dir_all(core.join("share")).unwrap();
        std::fs::write(core.join("share/tool.svg"), svg(colour)).unwrap();
    }
    std::fs::create_dir_all(state.app_folder("Tool").unwrap()).unwrap();
    let icon = |state: &State, version: &str| files::icon_file(state, state.app("Tool").unwrap(), version);
    assert_eq!(icon(&state, "2.0"), None, "its own: it has none");

    // One of its files: each version shows its own.
    set(&mut state, Some("Tool"), Setting::Icon(IconChoice::FromFiles("share/tool.svg".into()))).unwrap();
    assert_eq!(state.app("Tool").unwrap().icon_path.as_deref(), Some("share/tool.svg"));
    for (version, colour) in [("1.0", "red"), ("2.0", "blue")] {
        assert_eq!(std::fs::read(icon(&state, version).unwrap()).unwrap(), svg(colour), "{version}'s own file");
    }
    assert!(set(&mut state, Some("Tool"), Setting::Icon(IconChoice::FromFiles("share/none.svg".into()))).unwrap_err().contains("There's no share/none.svg"));
    assert!(set(&mut state, Some("Tool"), Setting::Icon(IconChoice::FromFiles("../../etc/passwd".into()))).unwrap_err().contains("isn't a path within"));

    // An image, the same in every version: instead of its files.
    let image = svg("green");
    set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Image { bytes: image.clone(), url: Some("https://example.com/i.svg".into()) })).unwrap();
    let app = state.app("Tool").unwrap();
    assert_eq!((app.icon_path.as_deref(), app.icon_url.as_deref()), (None, Some("https://example.com/i.svg")));
    for version in ["1.0", "2.0"] {
        assert_eq!(std::fs::read(icon(&state, version).unwrap()).unwrap(), image);
    }
    assert!(set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Image { bytes: b"not an image".to_vec(), url: None })).is_err());

    // One of its files again: the image goes.
    set(&mut state, Some("Tool"), Setting::Icon(IconChoice::FromFiles("share/tool.svg".into()))).unwrap();
    assert_eq!(files::find_icon(&state.app_folder("Tool").unwrap()), None);
    assert_eq!(state.app("Tool").unwrap().icon_url, None);
    // A version without the file: its own, else none.
    std::fs::remove_file(state.core_folder("Tool", "2.0").unwrap().join("share/tool.svg")).unwrap();
    assert_eq!(icon(&state, "2.0"), None);
    // Nor through a link out of its folder.
    std::os::unix::fs::symlink(root.join("elsewhere.svg"), state.core_folder("Tool", "2.0").unwrap().join("share/tool.svg")).unwrap();
    std::fs::write(root.join("elsewhere.svg"), svg("black")).unwrap();
    assert_eq!(icon(&state, "2.0"), None, "not through a link that leads out");

    // Its own again.
    set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Own)).unwrap();
    assert_eq!(state.app("Tool").unwrap().icon_path, None);
    assert_eq!(icon(&state, "1.0"), None);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn the_icon_themes_icon_comes_before_its_own_unless_its_own_is_chosen() {
    let root = std::env::temp_dir().join(format!("entwine-ops-icon-theme-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut state = library(&[("Tool", &["1.0"])]);
    state.defaults.library_location = root.join("library");
    let assets = state.version_folder("Tool", "1.0").unwrap().join(crate::state::ASSETS);
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("icon.svg"), br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"/>"#).unwrap();
    std::fs::create_dir_all(state.app_folder("Tool").unwrap()).unwrap();
    let icon = |state: &State| files::icon_file(state, state.app("Tool").unwrap(), "1.0");
    assert_eq!(icon(&state), Some(assets.join("icon.svg")), "its own: its files name no icon");

    // Its files name one the theme hasn't got: still its own.
    state.app_mut("Tool").unwrap().icon_name = Some("entwine-test-no-such-icon".into());
    assert_eq!(icon(&state), Some(assets.join("icon.svg")));

    // The theme has it: no file, the theme's by name.
    state.app_mut("Tool").unwrap().icon_name = Some(crate::icon_theme::TEST_NAME.into());
    assert_eq!(icon(&state), None);
    assert_eq!(files::themed_name(state.app("Tool").unwrap()), Some(crate::icon_theme::TEST_NAME));

    // Its own, chosen: kept, for every redraw and new version.
    let done = set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Own)).unwrap();
    assert_eq!(done.message, "“Tool” shows its own icon now");
    assert!(state.app("Tool").unwrap().own_icon);
    assert_eq!(icon(&state), Some(assets.join("icon.svg")));

    // The theme's again.
    let done = set(&mut state, Some("Tool"), Setting::Icon(IconChoice::Theme)).unwrap();
    assert!(done.message.contains("the icon theme's"), "{}", done.message);
    assert!(!state.app("Tool").unwrap().own_icon);
    assert_eq!(icon(&state), None);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn desktop_entries_follow_the_app_and_give_way_to_its_own() {
    use crate::desktop_entry::{Status, applications_folder, status};
    let root = std::env::temp_dir().join(format!("entwine-ops-menu-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(applications_folder());
    let mut state = library(&[("Tool", &["1.0", "2.0"]), ("Old", &["1.0"])]);
    state.defaults.library_location = root.join("library");
    for app in &mut state.apps {
        app.kind = crate::state::AppType::Program;
        for v in &app.versions {
            let core = root.join("library").join(&app.name).join("versions").join(&v.version_name).join("core");
            std::fs::create_dir_all(&core).unwrap();
            std::fs::write(core.join(&v.file_name), "#!/bin/sh\n").unwrap();
        }
    }
    let entwines = applications_folder().join("entwine-Tool.desktop");
    let read = |path: &std::path::Path| std::fs::read_to_string(path).unwrap_or_default();

    // Off (as for apps added before): nothing.
    assert!(!crate::desktop_entry::sync(&state).changed);
    assert_eq!(status(&state, state.app("Tool").unwrap()), Status::None);

    // On: Entwine's entry runs the active version.
    let done = set(&mut state, Some("Tool"), Setting::DesktopEntry(true)).unwrap();
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    assert!(read(&entwines).contains("/Tool/versions/2.0/core/Tool-2.0.AppImage"), "{}", read(&entwines));
    assert!(read(&entwines).contains("X-Entwine-App=Tool"));
    pin(&mut state, "Tool", Some("1.0")).unwrap();
    assert!(read(&entwines).contains("/versions/1.0/core/"), "pinned: it follows");
    set(&mut state, Some("Tool"), Setting::Terminal(true)).unwrap();
    assert!(read(&entwines).contains("Terminal=true") && read(&entwines).contains("Press Enter to close"));
    set(&mut state, Some("Tool"), Setting::Keywords(crate::state::parse_keywords("build, make;make  compile"))).unwrap();
    assert!(read(&entwines).contains("\nKeywords=build;make;compile;\n"), "{}", read(&entwines));

    // An AppImage's own entry comes along, but not what it says its window's
    // called, when that's known better.
    let core = root.join("library/Tool/versions/1.0/core");
    std::fs::write(core.join("tool.desktop"), "[Desktop Entry]\nName=Tool\nStartupWMClass=Comfy Desktop\nCategories=Graphics;\n").unwrap();
    state.apps[0].kind = crate::state::AppType::AppImage;
    assert!(crate::desktop_entry::sync(&state).changed);
    assert!(read(&entwines).contains("\nStartupWMClass=Comfy Desktop\n") && read(&entwines).contains("Categories=Graphics;"), "{}", read(&entwines));
    state.apps[0].window_class = Some("comfy-desktop".into());
    assert!(crate::desktop_entry::sync(&state).changed);
    assert!(read(&entwines).contains("\nStartupWMClass=comfy-desktop\n") && !read(&entwines).contains("Comfy Desktop"), "{}", read(&entwines));
    (state.apps[0].kind, state.apps[0].window_class) = (crate::state::AppType::Program, None);
    std::fs::remove_file(core.join("tool.desktop")).unwrap();

    // Renamed: the entry goes with it (its name, and where it runs from).
    rename_app(&mut state, "Tool", "Kit").unwrap();
    let renamed = applications_folder().join("entwine-Kit.desktop");
    assert!(!entwines.exists() && read(&renamed).contains("/library/Kit/versions/1.0/"), "{}", read(&renamed));
    assert!(read(&renamed).contains("\nKeywords=build;make;compile;Tool;\n"), "still found by its old name");

    // The app makes its own entry: Entwine's goes, and the app's is kept
    // pointing at the active version, marked as changed.
    let theirs = applications_folder().join("kit.desktop");
    let old_file = root.join("library/Kit/versions/2.0/core/Tool-2.0.AppImage");
    std::fs::write(&theirs, format!("[Desktop Entry]\nType=Application\nName=Kit\nExec=\"{}\" %F\n", old_file.display())).unwrap();
    assert!(crate::desktop_entry::sync(&state).changed);
    assert!(!renamed.exists(), "never two entries");
    assert!(read(&theirs).contains("/Kit/versions/1.0/core/Tool-1.0.AppImage\" %F"), "{}", read(&theirs));
    assert!(read(&theirs).contains(&format!("X-Entwine-Changed-Exec=\"{}\" %F", old_file.display())));
    assert!(matches!(status(&state, state.app("Kit").unwrap()), Status::Apps { changed: true, .. }));

    // Turned off: an entry the app made stays.
    set(&mut state, Some("Kit"), Setting::DesktopEntry(false)).unwrap();
    assert!(theirs.exists());

    // Someone else's entries are never touched.
    let other = applications_folder().join("other.desktop");
    std::fs::write(&other, "[Desktop Entry]\nType=Application\nName=Other\nExec=/opt/other\n").unwrap();
    set(&mut state, Some("Old"), Setting::DesktopEntry(true)).unwrap();
    assert_eq!(read(&other), "[Desktop Entry]\nType=Application\nName=Other\nExec=/opt/other\n");
    assert!(applications_folder().join("entwine-Old.desktop").exists());
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(applications_folder()).unwrap();
}
