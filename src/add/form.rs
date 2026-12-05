//! The Add to Library form: shown for each program dropped onto the window,
//! filled in with whatever the file says about itself (an AppImage says a
//! lot; a plain program or script, little more than its file name), to
//! check and change before it's added: its details, its icon, and its own
//! Version limit and Auto update.
//!
//! Every change is planned straight away against the library, so the form
//! always says what pressing "Add to Library" will do, or why it can't.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::addition::Addition;
use crate::files::Item;
use crate::inspect::{Inspection, Kind};
use crate::releases::source_address;
use crate::system::home_relative;
use crate::library::grid_icon_size;
use crate::recipe::Recipe;
use crate::state::{
    Details, AddAction, Outcome, Overrides, Plan, RunIn, Target, AutoUpdate, VersionLimit, check_folder_name,
};
use crate::widgets::{
    IconRow, IconSetting, choose_icon_image, combo_row, override_row, show_icon, shown_version_limit, version_limit_rows,
};
use crate::ops::IconChoice;
use crate::{Ctx, files, ops, widgets};

/// The choices of the "When added" drop-down, in order.
const ACTIONS: [AddAction; 2] = [AddAction::Copy, AddAction::Move];

/// What the form is about: what's being added, its program as chosen now
/// (a folder can have several), and where it was dropped.
struct Job {
    addition: Rc<Addition>,
    info: RefCell<Rc<Inspection>>,
    target: Target,
    /// A folder of its own chosen for a new app, instead of the library folder.
    location: RefCell<Option<OwnLocation>>,
    /// The recipe it was downloaded for (see `recipe`).
    recipe: Option<Rc<Recipe>>,
    /// The name and version suggested for the program chosen: they follow
    /// another program chosen, unless they've been changed.
    suggested: RefCell<(String, String)>,
}

/// A folder chosen to keep a new app in, and whether programs can run from
/// it (checked once, when it's chosen: see `files::can_run_programs`).
struct OwnLocation {
    path: PathBuf,
    runs_programs: Result<bool, String>,
}

impl Job {
    fn info(&self) -> Rc<Inspection> {
        self.info.borrow().clone()
    }

    /// The program, as a path within the version's `core` folder.
    fn program(&self) -> String {
        self.info.borrow().file_name.clone()
    }
}

/// What "Add to Library" hands on.
pub struct Chosen {
    pub plan: Plan,
    /// The program, inspected.
    pub info: Rc<Inspection>,
    pub action: AddAction,
    /// The app's icon, as chosen (see `ops::IconChoice`).
    pub icon: IconChoice,
    /// The recipe's `iconUrl`, when it couldn't be fetched and no other
    /// icon was chosen: remembered, so it's tried again (see `App::icon_url`).
    pub icon_url_to_retry: Option<String>,
    /// Everything to copy or move: the program, and what comes along.
    pub items: Vec<Item>,
}

/// The form's widgets. `glib::Downgrade` makes a weak version of it
/// (`FormWeak`; the macro makes it `pub`, so this has to be too), so the
/// widgets' own signal handlers can refer to the form without keeping it
/// alive forever (a reference cycle) once it's closed. Bringing it back
/// needs every one of these widgets alive, so each must be in the form.
#[derive(Clone, glib::Downgrade)]
pub struct Form {
    dialog: adw::Dialog,
    /// Which of the programs it is (hidden if there's only one).
    program: adw::ComboRow,
    name: adw::EntryRow,
    version: adw::EntryRow,
    app_id: adw::EntryRow,
    homepage: adw::EntryRow,
    /// Search keywords, for its desktop entry (a new app only).
    keywords: adw::EntryRow,
    source: adw::EntryRow,
    pattern: adw::EntryRow,
    auto_update: adw::ComboRow,
    executable: adw::SwitchRow,
    /// Unpack it (an AppImage added on its own: see `Details::unpack`).
    unpack: adw::SwitchRow,
    location: adw::ActionRow,
    /// "Change…" and "Use the Library Folder", on `location`.
    choose_location: gtk::Button,
    reset_location: gtk::Button,
    run_in: adw::ComboRow,
    launch: adw::EntryRow,
    limit: adw::ComboRow,
    /// The number for a Custom version limit.
    keep: adw::SpinRow,
    action: adw::ComboRow,
    /// A row for each of the addition's entries, in order: what goes into
    /// the version with the program.
    /// What goes into the version (see `files_group`): one row, opened to
    /// list them.
    files: adw::ExpanderRow,
    /// What adding will do, or why it can't.
    outcome: gtk::Label,
    add: adw::PreferencesRow,
}

/// Show the form for something dropped, as a new app or a new version of
/// one (`target`: where it was dropped). `info` is its likeliest program.
/// When "Add to Library" is pressed, `on_add` gets what to do. When the
/// form closes, either way, `on_closed` hears whether it was added.
pub fn show(
    ctx: &Ctx,
    addition: Rc<Addition>,
    info: Rc<Inspection>,
    target: Target,
    recipe: Option<Rc<Recipe>>,
    on_add: impl Fn(Chosen) + 'static,
    on_closed: impl Fn(bool) + 'static,
) {
    let state = ctx.store.state.borrow();
    let mut details = state.details(&info, &target);
    // (As `ops::plan_add` does; a recipe's own choice comes first.)
    if target == Target::NewApp && addition.needs_its_folder(&info.file_name) {
        details.run_in = Some(RunIn::Version);
    }
    if let Some(recipe) = &recipe {
        recipe.apply(&mut details);
    }
    let can_unpack = info.kind == Kind::AppImage && addition.can_unpack();
    let run_in_suggested = target == Target::NewApp && addition.needs_its_folder(&info.file_name) && details.run_in == Some(RunIn::Version);
    let job = Rc::new(Job {
        addition: addition.clone(),
        info: RefCell::new(info.clone()),
        target,
        location: RefCell::new(None),
        recipe,
        suggested: RefCell::new((details.name.clone(), details.version.clone())),
    });
    let own = details.overrides.clone().unwrap_or_default();
    let entry = |title: &str, text: Option<&str>| {
        adw::EntryRow::builder().title(title).text(text.unwrap_or_default()).build()
    };
    // The Custom limit's number until one is chosen: the default limit, if
    // it is one.
    let start = match own.version_limit.unwrap_or(state.defaults.version_limit) {
        VersionLimit::Keep(n) => n,
        VersionLimit::Unlimited => 3,
    };
    // The form only reads these when it's submitted, so they accept every choice.
    let (limit, keep) = version_limit_rows(Some(state.defaults.version_limit), own.version_limit, start, |_| Ok(()));
    let programs: Vec<&str> = addition.programs.iter().map(String::as_str).collect();
    let run_in = details.run_in.unwrap_or_default();
    let form = Form {
        dialog: adw::Dialog::builder()
            .title(match &job.target {
                Target::NewApp => "Add to Library".to_string(),
                Target::VersionOf(name) => format!("New Version of {name}"),
            })
            .content_width(560)
            .content_height(760)
            .build(),
        program: combo_row("Program", &programs, 0, |_| true),
        name: entry("Name", Some(&details.name)),
        version: entry("Version", Some(&details.version)),
        app_id: entry("App ID", details.app_id.as_deref()),
        homepage: entry("Homepage", details.homepage_url.as_deref()),
        keywords: entry("Search keywords, separated by commas, semicolons or spaces", Some(&details.keywords.join(", "))),
        source: entry("Source (repository, update feed or zsync file)", details.source_url.as_deref()),
        pattern: entry("Release file pattern", details.asset_pattern.as_deref()),
        auto_update: override_row(
            "Auto update",
            state.defaults.auto_update.label(),
            AutoUpdate::ALL.iter().map(|s| (*s, s.label().to_string())).collect(),
            own.auto_update,
            |_| true,
        ),
        executable: adw::SwitchRow::builder()
            .title("Executable")
            .subtitle("Allow its file to run as a program")
            .active(details.executable)
            .build(),
        unpack: adw::SwitchRow::builder()
            .title("Unpack")
            .subtitle(unpack_subtitle(&info))
            .active(details.unpack && can_unpack)
            .visible(can_unpack)
            .build(),
        run_in: {
            let row = combo_row("Run in", &RunIn::ALL.map(RunIn::label), RunIn::ALL.iter().position(|r| *r == run_in).unwrap_or(0), |_| true);
            row.set_subtitle(widgets::RUN_IN);
            row
        },
        launch: entry("Launch options", details.launch_options.as_deref()),
        location: adw::ActionRow::builder().title("Location").use_markup(false).build(),
        choose_location: gtk::Button::builder().label("Change…").valign(gtk::Align::Center).build(),
        reset_location: gtk::Button::builder()
            .icon_name("edit-undo-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text("Use the Library Folder")
            .build(),
        limit,
        keep,
        action: combo_row(
            "When added",
            // (Its files are always moved from where it was unpacked.)
            &match addition.archive {
                Some(_) => ["Keep the archive", "Delete the archive"],
                None => ["Copy it into the library", "Move it into the library"],
            },
            ACTIONS.iter().position(|a| *a == state.add_action).unwrap_or(0),
            |_| true,
        ),
        files: adw::ExpanderRow::new(),
        outcome: gtk::Label::builder().wrap(true).xalign(0.0).margin_start(12).margin_end(12).build(),
        add: widgets::button_row("Add to Library", None),
    };
    drop(state);
    form.add.add_css_class("suggested-action");

    // The app's icon, as chosen here: shared by its row, the big one at
    // the top, and "Add to Library".
    let icon_choice = Rc::new(RefCell::new(initial_icon(ctx, &job)));
    // Whether another icon's been chosen in the form.
    let icon_changed = Rc::new(Cell::new(false));
    let preview = gtk::Image::builder().pixel_size(grid_icon_size(&ctx.store.state.borrow())).halign(gtk::Align::Center).build();
    let page = adw::PreferencesPage::new();
    page.add(&hero(&job, &preview));
    if let Some(recipe) = &job.recipe {
        page.add(&recipe_group(recipe));
        // Downloaded into the cache: always moved from there, never copied.
        form.action.set_visible(false);
    }

    let is_appimage = matches!(info.kind, Kind::AppImage | Kind::AppImageLegacy);
    let guessed_from = match (&addition.archive, addition.folder) {
        (Some(_), _) => "the archive's name",
        (None, true) => "the folder's name",
        (None, false) => "the file name",
    };
    let app = adw::PreferencesGroup::builder().title("App").build();
    let about = if job.recipe.is_some() {
        format!("From the recipe, where it says. Anything else is guessed from {guessed_from}.")
    } else if is_appimage {
        format!("Read from inside the AppImage, where it had them. Anything else is guessed from {guessed_from}.")
    } else {
        format!("Programs and scripts don't carry details about themselves, so these are guessed from {guessed_from}.")
    };
    widgets::explain(&app, &about);
    // Only with more than one program is there a choice.
    form.program.set_visible(addition.programs.len() > 1);
    app.add(&form.program);
    // A new version goes into its app, whatever its name.
    form.name.set_sensitive(job.target == Target::NewApp);
    app.add(&form.name);
    app.add(&icon_row(ctx, &job, &icon_choice, &icon_changed, &preview));
    app.add(&form.version);
    // Only AppImages have one; it's how new versions are recognised. Hidden
    // rather than left out, so it stays alive (see `Form`).
    form.app_id.set_visible(is_appimage);
    app.add(&form.app_id);
    app.add(&form.homepage);
    // Found by in the app launcher, besides its name (see `desktop_entry`).
    form.keywords.set_visible(job.target == Target::NewApp);
    form.keywords.set_tooltip_text(Some("Words it's found by in the app launcher, besides its name"));
    app.add(&form.keywords);
    page.add(&app);

    page.add(&files_group(&form, &addition, run_in_suggested));

    let updates = adw::PreferencesGroup::builder().title("Updates").build();
    widgets::explain(
        &updates,
        "Where new versions are published. With a GitHub or Codeberg repository, an update feed (a …-linux.yml address) \
         or a zsync file (a ….zsync address), its page in the Library can check for and install the latest version. \
         The pattern picks the release's file, with * for the version.",
    );
    updates.add(&form.source);
    updates.add(&form.pattern);
    updates.add(&form.auto_update);
    page.add(&updates);

    let options = adw::PreferencesGroup::builder().title("Options").build();
    widgets::explain(&options, widgets::RUN_IN_AND_LAUNCH_OPTIONS);
    form.location.add_suffix(&form.reset_location);
    form.location.add_suffix(&form.choose_location);
    form.show_location(ctx, &job);
    options.add(&form.location);
    options.add(&form.executable);
    options.add(&form.unpack);
    options.add(&form.run_in);
    options.add(&form.launch);
    options.add(&form.limit);
    options.add(&form.keep);
    options.add(&form.action);
    page.add(&options);

    // What will happen, right above the button that does it.
    let button_list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
    button_list.append(&form.add);
    let end = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).build();
    end.append(&form.outcome);
    end.append(&button_list);
    let end_group = adw::PreferencesGroup::new();
    end_group.add(&end);
    page.add(&end_group);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    form.dialog.set_child(Some(&toolbar));

    // Re-plan on every change.
    let refresh = || glib::clone!(#[weak] form, #[strong] ctx, #[strong] job, move || form.refresh(&ctx, &job));
    for row in form.entries() {
        let refresh = refresh();
        row.connect_changed(move |_| refresh());
    }
    let changed = refresh();
    form.executable.connect_active_notify(move |_| changed());
    let changed = refresh();
    form.unpack.connect_active_notify(move |_| changed());
    for row in [&form.auto_update, &form.limit, &form.action, &form.run_in] {
        let refresh = refresh();
        row.connect_selected_notify(move |_| refresh());
    }
    let changed = refresh();
    form.keep.connect_value_notify(move |_| changed());
    form.choose_location.connect_clicked(glib::clone!(
        #[weak] form,
        #[strong] ctx,
        #[strong] job,
        move |_| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] job,
                async move {
                    let start = match &*job.location.borrow() {
                        Some(own) => own.path.clone(),
                        None => ctx.store.state.borrow().defaults.library_location.clone(),
                    };
                    let Some(path) = crate::moving::choose_folder(&ctx, "Keep It In", &start).await else { return };
                    let runs_programs = files::can_run_programs(&path).map_err(|e| e.to_string());
                    let library = ctx.store.state.borrow().defaults.library_location.clone();
                    // The library folder chosen this way is just the library folder.
                    job.location.replace((path != library).then_some(OwnLocation { path, runs_programs }));
                    form.show_location(&ctx, &job);
                    form.refresh(&ctx, &job);
                }
            ));
        }
    ));
    form.reset_location.connect_clicked(glib::clone!(
        #[weak] form,
        #[strong] ctx,
        #[strong] job,
        move |_| {
            job.location.replace(None);
            form.show_location(&ctx, &job);
            form.refresh(&ctx, &job);
        }
    ));
    form.program.connect_selected_notify(glib::clone!(
        #[weak] form,
        #[strong] ctx,
        #[strong] job,
        move |row| {
            let Some(program) = job.addition.programs.get(row.selected() as usize) else { return };
            match job.addition.program(program) {
                Ok(info) => {
                    let details = ctx.store.state.borrow().details(&info, &job.target);
                    let (name, version) = job.suggested.replace((details.name.clone(), details.version.clone()));
                    if form.name.text() == name {
                        form.name.set_text(&details.name);
                    }
                    if form.version.text() == version {
                        form.version.set_text(&details.version);
                    }
                    job.info.replace(Rc::new(info));
                }
                Err(e) => ctx.toast(&format!("Couldn't read {program}: {e}")),
            }
            form.refresh(&ctx, &job);
        }
    ));

    // "Add to Library", or Enter in any of the fields.
    let added = Rc::new(Cell::new(false));
    let submit = Rc::new(glib::clone!(
        #[weak] form,
        #[strong] ctx,
        #[strong] job,
        #[strong] added,
        move || {
            let (Some(plan), _, true) = form.evaluate(&ctx, &job) else { return };
            let items = job.addition.items(&plan.core_folder());
            added.set(true);
            let icon = icon_choice.borrow().clone();
            let icon_url_to_retry = job
                .recipe
                .as_ref()
                .filter(|recipe| matches!(recipe.icon, Some(Err(_))) && !icon_changed.get())
                .and_then(|recipe| recipe.icon_url.clone());
            on_add(Chosen { plan, info: job.info(), action: form.add_action(), icon, icon_url_to_retry, items });
            form.dialog.close();
        }
    ));
    widgets::on_activated(&form.add, glib::clone!(#[strong] submit, move || submit()));
    for row in form.entries() {
        row.connect_entry_activated(glib::clone!(#[strong] submit, move |_| submit()));
    }
    form.dialog.connect_closed(move |_| on_closed(added.get()));

    form.refresh(ctx, &job);
    form.dialog.present(Some(&ctx.window));
    form.name.grab_focus();
}

/// The name of `files_group`'s rows, to find them by (see `file_rows`).
const FILE_ROW: &str = "entwine-file";

/// "In the Folder" (for a folder) or "Files": everything going into the
/// version, the program among it. Hidden if the program is all there is.
/// `run_in_suggested`: Run in starts as the version's folder because the
/// program looks for its files there (see `Addition::needs_its_folder`), so
/// it says why.
fn files_group(form: &Form, addition: &Addition, run_in_suggested: bool) -> adw::PreferencesGroup {
    let (title, about) = if addition.folder {
        let title = if addition.archive.is_some() { "In the Archive" } else { "In the Folder" };
        (title, format!("Everything in {} goes into the version, as it is: each version has its own.", addition.name()))
    } else {
        ("Files", "The program, and everything added with it, go into the version together: each version has its own.".to_string())
    };
    // What it needs to know about these ones stays in sight.
    let mut description = String::new();
    if run_in_suggested {
        description += " Run in is set to Version's folder, below: its program looks for these files in the folder it's started in.";
    }
    if addition.appimages > 1 {
        description += " Several of them are AppImages, each usually an app of its own: to add them as separate apps, \
                         add them one at a time.";
    }
    let group = adw::PreferencesGroup::builder().title(title).description(description.trim_start()).build();
    widgets::explain(&group, &about);
    for entry in &addition.entries {
        let row = adw::ActionRow::builder().title(&entry.name).use_markup(false).name(FILE_ROW).build(); // names may contain "&" or "<"
        row.add_prefix(&gtk::Image::from_icon_name(if entry.folder { "folder-symbolic" } else { "text-x-generic-symbolic" }));
        form.files.add_row(&row);
    }
    let folders = addition.entries.iter().filter(|entry| entry.folder).count();
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    form.files.set_title(&match (folders, addition.entries.len() - folders) {
        (0, files) => count(files, "file", "files"),
        (folders, 0) => count(folders, "folder", "folders"),
        (folders, files) => format!("{} and {}", count(folders, "folder", "folders"), count(files, "file", "files")),
    });
    form.files.set_use_markup(false);
    group.add(&form.files);
    group.set_visible(addition.entries.len() > 1);
    group
}

impl Form {
    fn entries(&self) -> [&adw::EntryRow; 8] {
        [&self.name, &self.version, &self.app_id, &self.homepage, &self.keywords, &self.source, &self.pattern, &self.launch]
    }

    /// The rows of what goes into the version, in order (see `files_group`).
    fn file_rows(&self) -> Vec<adw::ActionRow> {
        let mut rows = Vec::new();
        let mut todo = vec![self.files.clone().upcast::<gtk::Widget>()];
        // Depth first, in order: as they were added.
        while let Some(widget) = todo.pop() {
            if widget.widget_name() == FILE_ROW
                && let Ok(row) = widget.clone().downcast::<adw::ActionRow>()
            {
                rows.push(row);
                continue;
            }
            let children: Vec<gtk::Widget> = std::iter::successors(widget.first_child(), |child| child.next_sibling()).collect();
            todo.extend(children.into_iter().rev());
        }
        rows
    }

    /// The details as typed, or what's wrong with them. Marks the fields
    /// that are wrong.
    fn details(&self) -> Result<Details, String> {
        let name = check_field(&self.name, "Name");
        let version = check_field(&self.version, "Version");
        let launch_options = self.launch.text().trim().to_string();
        let launch_check = crate::launch::check(&launch_options).map_err(|e| format!("Launch options: {e}"));
        widgets::mark(&self.launch, launch_check.is_ok());
        // Index 0 is "Default"; the strategies start at 1.
        let auto_update = (self.auto_update.selected() as usize).checked_sub(1).and_then(|i| AutoUpdate::ALL.get(i)).copied();
        Ok(Details {
            name: name?,
            version: version?,
            app_id: optional(&self.app_id),
            // Any page of a repository means the repository, so a
            // pasted link to its Releases page works too.
            source_url: optional(&self.source).map(|url| source_address(&url).unwrap_or(url)),
            asset_pattern: optional(&self.pattern),
            homepage_url: optional(&self.homepage),
            executable: self.executable.is_active(),
            overrides: Some(Overrides {
                // Set by `evaluate`, from the job.
                library_location: None,
                auto_update,
                version_limit: shown_version_limit(&self.limit, &self.keep),
            }),
            run_in: RunIn::ALL.get(self.run_in.selected() as usize).copied(),
            launch_options: launch_check.map(|()| Some(launch_options))?,
            keywords: crate::state::parse_keywords(&self.keywords.text()),
            // Set by `evaluate`, from the job.
            sha256: None,
            desktop_entry: None,
            // (Hidden, and off, for anything else.)
            unpack: self.unpack.is_visible() && self.unpack.is_active(),
            // Set by `evaluate`, from the job.
            pre_releases: false,
        })
    }

    fn add_action(&self) -> AddAction {
        // (Hidden, and moving, for a download: see `show`.)
        if !self.action.is_visible() {
            return AddAction::Move;
        }
        ACTIONS.get(self.action.selected() as usize).copied().unwrap_or_default()
    }

    /// The plan for what's in the form (if it's a program, and the details
    /// can be used), what adding it will do or why it can't be added, and
    /// whether it can.
    fn evaluate(&self, ctx: &Ctx, job: &Job) -> (Option<Plan>, String, bool) {
        let mut details = match self.details() {
            Ok(details) => details,
            Err(problem) => return (None, problem, false),
        };
        details.sha256 = job.addition.archive.as_ref().map(|archive| archive.sha256.clone());
        // (Not in the form: the recipe's, if it says.)
        details.desktop_entry = job.recipe.as_ref().and_then(|recipe| recipe.desktop_entry);
        // (Nor this: the recipe's, else what the file's update information asks.)
        details.pre_releases = job.recipe.as_ref().and_then(|recipe| recipe.pre_releases).unwrap_or(job.info().meta.pre_releases);
        let own = job.location.borrow();
        if let (Some(own), Some(overrides)) = (own.as_ref(), details.overrides.as_mut()) {
            overrides.library_location = Some(own.path.clone());
        }
        let state = ctx.store.state.borrow();
        let info = job.info();
        let Some(plan) = state.plan_with(&info, &details, &job.target) else {
            return (None, "It isn't a program".into(), false);
        };
        let (mut text, ok) = describe(&plan, self.add_action(), &job.addition);
        if !ok {
            return (Some(plan), text, false);
        }
        if let Some(own) = own.as_ref() {
            let shown = home_relative(&own.path);
            if !own.path.is_dir() {
                return (Some(plan), crate::state::unavailable(&own.path), false);
            }
            match &own.runs_programs {
                Err(e) => return (Some(plan), format!("Nothing can be saved in {shown}: {e}"), false),
                Ok(false) => text += &format!(" Programs can't run from {shown} (its drive doesn't allow it), so it won't launch."),
                Ok(true) => {}
            }
        }
        // For a new version, the limit chosen here is its app's new limit.
        // Like on its page, that can't be below the versions it has: which
        // to remove is the user's choice, there.
        let own_limit = details.overrides.and_then(|o| o.version_limit);
        if let Target::VersionOf(name) = &job.target
            && let Some(problem) = state
                .app(name)
                .and_then(|app| state.limit_problem(app, own_limit.unwrap_or(state.defaults.version_limit)))
        {
            return (Some(plan), problem, false);
        }
        (Some(plan), text, true)
    }

    /// Where it will go: the library folder, a folder chosen for it, or
    /// (for a new version) wherever its app is.
    fn show_location(&self, ctx: &Ctx, job: &Job) {
        let state = ctx.store.state.borrow();
        let library = || format!("Library folder ({})", home_relative(&state.defaults.library_location));
        let subtitle = match (&job.target, &*job.location.borrow()) {
            (Target::VersionOf(name), _) => match state.app(name).and_then(|app| app.overrides.library_location.as_deref()) {
                Some(location) => format!("With the other versions of “{name}”, in {}", home_relative(location)),
                None => format!("With the other versions of “{name}”, in the library folder"),
            },
            (Target::NewApp, Some(own)) => home_relative(&own.path),
            (Target::NewApp, None) => library(),
        };
        self.location.set_subtitle(&subtitle);
        // A new version goes with its app: moving that is on its page.
        let new_app = job.target == Target::NewApp;
        self.choose_location.set_visible(new_app);
        self.reset_location.set_visible(new_app && job.location.borrow().is_some());
    }

    /// Say what adding will do now, and enable "Add to Library" only if it can.
    fn refresh(&self, ctx: &Ctx, job: &Job) {
        let (_, text, ok) = self.evaluate(ctx, job);
        // A new version runs (or not) like the app's other versions.
        let new_app = job.target == Target::NewApp;
        self.executable.set_sensitive(new_app);
        self.executable.set_subtitle(if new_app {
            "Allow its file to run as a program"
        } else {
            "Follows the app's other versions; change it on its page in the Library"
        });
        // Which of them is the program, as it's chosen: said with them
        // closed, too.
        let program = job.program();
        self.files.set_subtitle(&format!("The program: {program}"));
        for (row, entry) in self.file_rows().iter().zip(&job.addition.entries) {
            row.set_subtitle(match (job.addition.holds(entry, &program), entry.folder) {
                (true, false) => "The program",
                (true, true) => "Folder, with the program in it",
                (false, true) => "Folder",
                (false, false) => "File",
            });
        }
        // Nothing to update from without a source it can be checked from;
        // its choice is kept, for when it has one.
        let source = self.source.text();
        let unavailable = match source.trim() {
            "" => Some(crate::releases::NO_SOURCE),
            source if crate::releases::source_address(source).is_none() => Some(crate::releases::NOT_A_SOURCE),
            _ => None,
        };
        self.auto_update.set_sensitive(unavailable.is_none());
        self.auto_update.set_subtitle(&unavailable.map(|why| format!("Unavailable: {why}")).unwrap_or_default());
        self.outcome.set_label(&text);
        if ok {
            self.outcome.remove_css_class("error");
        } else {
            self.outcome.add_css_class("error");
        }
        self.add.set_sensitive(ok);
    }
}

/// The app's icon (`preview`: see `icon_row`), the dropped file or
/// folder's name, and what kind of program it is.
fn hero(job: &Job, preview: &gtk::Image) -> adw::PreferencesGroup {
    let info = job.info();
    let mut facts = info.kind.label().to_string();
    if let Some(interpreter) = &info.interpreter {
        facts += &format!(" ({interpreter})");
    }
    facts = if job.addition.archive.is_some() {
        format!("Archive · {facts}")
    } else if job.addition.folder {
        format!("Folder · {facts}")
    } else {
        format!("{facts} · {}", glib::format_size(info.size))
    };
    // What was dropped, by its name; from a recipe, the app, by the
    // recipe's name, then the file that was downloaded for it.
    let title = match &job.recipe {
        Some(recipe) => {
            facts = format!("{} · {facts}", job.addition.name());
            recipe.title()
        }
        None => job.addition.name(),
    };

    let hero = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    hero.append(preview);
    hero.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["title-2"])
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar) // long names without spaces
            .justify(gtk::Justification::Center)
            .build(),
    );
    hero.append(&gtk::Label::builder().label(&facts).css_classes(["dim-label"]).build());
    if let Some(warning) = crate::inspect::processor_warning(info.processor) {
        hero.append(&processor_warning_label(&warning));
    }
    if let Some(summary) = &info.meta.summary {
        hero.append(&gtk::Label::builder().label(summary).wrap(true).justify(gtk::Justification::Center).build());
    }
    let group = adw::PreferencesGroup::new();
    group.add(&hero);
    group
}

/// A warning that a program is for another processor (see
/// `inspect::processor_warning`), under its name: here and on its page.
pub fn processor_warning_label(warning: &str) -> gtk::Box {
    let line = gtk::Box::builder().spacing(6).halign(gtk::Align::Center).css_classes(["warning"]).build();
    line.append(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    line.append(&gtk::Label::builder().label(warning).wrap(true).justify(gtk::Justification::Center).build());
    line
}

/// The icon the app starts with in the form: the recipe's (a file among
/// its own, where the release has it, else the image fetched for it);
/// for a new version, its app's; else its own.
fn initial_icon(ctx: &Ctx, job: &Job) -> IconChoice {
    if let Some(recipe) = &job.recipe {
        if let Some(path) = &recipe.icon_path
            && job.addition.image_files().iter().any(|(found, _)| found == path)
        {
            return IconChoice::FromFiles(path.clone());
        }
        return match &recipe.icon {
            Some(Ok(bytes)) => IconChoice::Image { bytes: bytes.clone(), url: recipe.icon_url.clone() },
            _ => IconChoice::Theme,
        };
    }
    let Target::VersionOf(name) = &job.target else { return IconChoice::Theme };
    let state = ctx.store.state.borrow();
    let Some(app) = state.app(name) else { return IconChoice::Theme };
    if let Some(path) = &app.icon_path {
        return IconChoice::FromFiles(path.clone());
    }
    match state.app_folder(name).and_then(|folder| files::find_icon(&folder)).and_then(|path| std::fs::read(path).ok()) {
        Some(bytes) => IconChoice::Image { bytes, url: app.icon_url.clone() },
        None if app.own_icon => IconChoice::Own,
        None => IconChoice::Theme,
    }
}

/// The app's Icon row (see `widgets::IconRow`), for `choice`, which it
/// changes (and then says so in `changed`); `preview`, at the top, shows
/// it too.
fn icon_row(ctx: &Ctx, job: &Job, choice: &Rc<RefCell<IconChoice>>, changed: &Rc<Cell<bool>>, preview: &gtk::Image) -> adw::ActionRow {
    let images = Rc::new(job.addition.image_files());
    let info = job.info();
    let own = info.meta.icon.as_ref().map(|icon| icon.0.clone());
    // With none of its own, the icon theme's its files name, if it has it.
    let themed = info.meta.icon_name.clone().filter(|name| crate::icon_theme::has(name));
    let fallback = themed.clone().unwrap_or_else(|| info.kind.icon_name().to_string());
    let row = IconRow::new();
    let shown: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[strong] choice,
        #[strong] images,
        #[strong] themed,
        #[weak] row,
        #[weak] preview,
        move || {
            let choice = choice.borrow();
            let setting = match &*choice {
                IconChoice::Theme => IconSetting::unchosen(false, own.is_some(), themed.as_deref()),
                IconChoice::Own => IconSetting::unchosen(true, own.is_some(), themed.as_deref()),
                IconChoice::Image { url, .. } => IconSetting::Image { url: url.as_deref() },
                IconChoice::FromFiles(path) => IconSetting::FromFiles { path, missing: None },
            };
            let bytes = match &*choice {
                // (The icon theme's is shown by name: `fallback`.)
                IconChoice::Theme | IconChoice::Own if matches!(setting, IconSetting::Theme { .. }) => None,
                IconChoice::Theme | IconChoice::Own => own.clone(),
                IconChoice::Image { bytes, .. } => Some(bytes.clone()),
                IconChoice::FromFiles(path) => images.iter().find(|(found, _)| found == path).and_then(|(_, file)| std::fs::read(file).ok()),
            };
            show_icon(&preview, bytes.as_deref(), &fallback);
            let texture = bytes.and_then(|bytes| gtk::gdk::Texture::from_bytes(&glib::Bytes::from(&bytes)).ok());
            row.show(texture.as_ref(), &fallback, &setting, !images.is_empty(), themed.is_some(), own.is_some());
        }
    ));
    shown();
    // Once another's chosen.
    let show: Rc<dyn Fn()> = Rc::new(glib::clone!(#[strong] changed, move || {
        changed.set(true);
        shown();
    }));

    let actions = gio::SimpleActionGroup::new();
    let choose = gio::SimpleAction::new("choose", None);
    choose.connect_activate(glib::clone!(#[strong] ctx, #[strong] choice, #[strong] show, move |_, _| {
        glib::spawn_future_local(glib::clone!(#[strong] ctx, #[strong] choice, #[strong] show, async move {
            if let Some(bytes) = choose_icon_image(&ctx).await {
                choice.replace(IconChoice::Image { bytes, url: None });
                show();
            }
        }));
    }));
    actions.add_action(&choose);
    let from_files = gio::SimpleAction::new("files", None);
    from_files.connect_activate(glib::clone!(#[strong] ctx, #[strong] choice, #[strong] show, #[strong] images, move |_, _| {
        let (choice, show) = (choice.clone(), show.clone());
        widgets::choose_image_file(&ctx, (*images).clone(), move |path| {
            choice.replace(IconChoice::FromFiles(path));
            show();
        });
    }));
    actions.add_action(&from_files);
    for (action, chosen) in [("theme", IconChoice::Theme), ("own", IconChoice::Own)] {
        let action = gio::SimpleAction::new(action, None);
        action.connect_activate(glib::clone!(#[strong] choice, #[strong] show, move |_, _| {
            choice.replace(chosen.clone());
            show();
        }));
        actions.add_action(&action);
    }
    row.row.insert_action_group("icon", Some(&actions));
    row.row
}

/// A field that's also a folder name, checked; marked as wrong if it is.
fn check_field(row: &adw::EntryRow, label: &str) -> Result<String, String> {
    let result = check_folder_name(&row.text()).map_err(|e| format!("{label}: {e}"));
    widgets::mark(row, result.is_ok());
    result
}


/// Where the form's details came from, for an app added from a recipe, and
/// what it sets that changes how the app runs, to look at before adding.
fn recipe_group(recipe: &Recipe) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("From a Recipe")
        .description(format!(
            "Its latest release was downloaded from {}, and these details are filled in from the recipe. Check \
             them before adding it.",
            recipe.source_url
        ))
        .build();
    if let Some(url) = &recipe.icon_url {
        let row = adw::ActionRow::builder().title("Icon").subtitle(url).use_markup(false).subtitle_selectable(true).build();
        if let Some(Err(why)) = &recipe.icon {
            row.set_subtitle(&format!(
                "{url}\nCouldn't be used: {why}. It's tried again later (when Entwine starts or rescans the library, \
                 and when it updates apps in the background), until another icon is chosen."
            ));
            row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
            row.add_css_class("warning");
        }
        group.add(&row);
    }
    for (setting, value) in recipe.to_review() {
        let row = adw::ActionRow::builder().title(setting).subtitle(value).use_markup(false).subtitle_selectable(true).build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
        row.add_css_class("warning");
        group.add(&row);
    }
    group
}

/// A field that may be left empty.
fn optional(row: &adw::EntryRow) -> Option<String> {
    let text = row.text().trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// What the Unpack switch says: why it's on, for an AppImage that can't run
/// here as it is.
fn unpack_subtitle(info: &Inspection) -> &'static str {
    if info.needs_missing_fuse {
        "It needs FUSE 2 (libfuse.so.2) to run as it is, which this computer doesn't have, so it runs unpacked"
    } else {
        "Run it from its files, unpacked: it starts faster, and runs without FUSE, but takes more room"
    }
}

/// What adding a planned program (with everything else in `addition`
/// going into its version) will do, and whether it can be added at all.
fn describe(plan: &Plan, action: AddAction, addition: &Addition) -> (String, bool) {
    let name = &plan.entry.name;
    let version = &plan.version().version_name;
    let unpacked = plan.version().unpacked;
    let verb = match (&addition.archive, action) {
        _ if unpacked => "unpacked",
        (Some(_), _) => "unpacked",
        (None, AddAction::Copy) => "copied",
        (None, AddAction::Move) => "moved",
    };
    let folder = home_relative(&plan.core_folder());
    let files = addition.entries.len();
    let what = if files > 1 || unpacked || plan.version().file_name.contains('/') { "Its files" } else { "Its file" };
    let mut destination = format!("{what} will be {verb} to {folder}.");
    if unpacked {
        destination += match action {
            AddAction::Copy => " The AppImage is kept.",
            AddAction::Move => " The AppImage is deleted once it's unpacked.",
        };
    }
    match &plan.outcome {
        Outcome::NewApp => (format!("Adds “{name}” {version} to the library as a new app. {destination}"), true),
        Outcome::Active => (
            format!("Adds version {version} to “{name}”, which is already in the library, as its active version. {destination}"),
            true,
        ),
        Outcome::NotActive { active } => (
            format!("Adds version {version} to “{name}”, which is already in the library. {active} stays its active version. {destination}"),
            true,
        ),
        refusing => {
            let why = ops::refused(refusing, meant_for(plan), version, Some(ops::Via::Window)).unwrap_or_default();
            (format!("{why}."), false)
        }
    }
}

/// Why a planned file can't be added however its form is filled in, as a
/// heading and an explanation: it was dropped in the wrong place, or it's
/// already there. `None` if it may be addable.
pub fn refusal(plan: &Plan) -> Option<(&'static str, String)> {
    let heading = match plan.outcome {
        Outcome::BelongsTo { .. } => "Already in the Library",
        Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } => "A Different App",
        Outcome::AlreadyKnown => "Version Already Added",
        Outcome::AppGone => "App Removed",
        _ => return None,
    };
    let why = ops::refused(&plan.outcome, meant_for(plan), &plan.version().version_name, Some(ops::Via::Window))?;
    Some((heading, format!("{why}.")))
}

/// The app a planned file was meant for: the one whose page it was
/// dropped on, or the new app it would be.
fn meant_for(plan: &Plan) -> &str {
    match &plan.target {
        Target::VersionOf(name) => name,
        Target::NewApp => &plan.entry.name,
    }
}
