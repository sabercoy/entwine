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

use crate::adding::{Addition, Place};
use crate::files::Item;
use crate::inspect::{Inspection, Kind, github_repo};
use crate::library::grid_icon_size;
use crate::recipe::Recipe;
use crate::state::{
    Details, DropAction, Outcome, Overrides, Plan, RunIn, Target, UpdateStrategy, VersionLimit, check_folder_name,
};
use crate::widgets::{
    IconEditor, choose_icon_image, combo_row, home_relative, override_row, show_icon, shown_version_limit, version_limit_rows,
};
use crate::{Ctx, files, widgets};

/// The choices of the "When added" drop-down, in order.
const ACTIONS: [DropAction; 2] = [DropAction::Copy, DropAction::Move];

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
    pub action: DropAction,
    /// The icon chosen for the app, if one was.
    pub icon: Option<Vec<u8>>,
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
    /// Which of a folder's programs it is (hidden if there's only one).
    program: adw::ComboRow,
    name: adw::EntryRow,
    version: adw::EntryRow,
    app_id: adw::EntryRow,
    homepage: adw::EntryRow,
    source: adw::EntryRow,
    pattern: adw::EntryRow,
    auto_update: adw::ComboRow,
    executable: adw::SwitchRow,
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
    /// A row for each of the addition's extras, in order, choosing its `Place`.
    extras: gtk::ListBox,
    /// What adding will do, or why it can't.
    outcome: gtk::Label,
    add: adw::ButtonRow,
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
    let state = ctx.state.borrow();
    let mut details = state.details(&info, &target);
    if let Some(recipe) = &recipe {
        recipe.apply(&mut details);
    }
    let job = Rc::new(Job { addition: addition.clone(), info: RefCell::new(info.clone()), target, location: RefCell::new(None), recipe });
    let own = details.overrides.clone().unwrap_or_default();
    let entry = |title: &str, text: Option<&str>| {
        adw::EntryRow::builder().title(title).text(text.unwrap_or_default()).build()
    };
    // The Custom limit's number until one is chosen: the default limit, if
    // it is one.
    let start = match own.version_limit.unwrap_or(state.overridable.version_limit) {
        VersionLimit::Keep(n) => n,
        VersionLimit::Unlimited => 3,
    };
    // The form only reads these when it's submitted, so they accept every choice.
    let (limit, keep) = version_limit_rows(Some(state.overridable.version_limit), own.version_limit, start, |_| Ok(()));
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
        source: entry("Source (GitHub repository)", details.source_url.as_deref()),
        pattern: entry("Release file pattern", details.asset_pattern.as_deref()),
        auto_update: override_row(
            "Auto update",
            state.overridable.update_strategy.label(),
            UpdateStrategy::ALL.iter().map(|s| (*s, s.label().to_string())).collect(),
            own.update_strategy,
            |_| true,
        ),
        executable: adw::SwitchRow::builder()
            .title("Executable")
            .subtitle("Allow its file to run as a program")
            .active(details.executable)
            .build(),
        run_in: combo_row(
            "Run in",
            &RunIn::ALL.map(RunIn::label),
            RunIn::ALL.iter().position(|r| *r == run_in).unwrap_or(0),
            |_| true,
        ),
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
            &["Copy it into the library", "Move it into the library"],
            ACTIONS.iter().position(|a| *a == state.drop_action).unwrap_or(0),
            |_| true,
        ),
        extras: gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build(),
        outcome: gtk::Label::builder().wrap(true).xalign(0.0).margin_start(12).margin_end(12).build(),
        add: adw::ButtonRow::builder().title("Add to Library").build(),
    };
    drop(state);
    // `add_css_class`, not the builder's `.css_classes(..)`: that would
    // replace the row's own style classes instead of adding to them.
    form.add.add_css_class("suggested-action");

    // The icon chosen for the app, if one has been: shared by the icon's
    // buttons and "Add to Library".
    let chosen_icon: Rc<RefCell<Option<Vec<u8>>>> = Rc::default();
    let page = adw::PreferencesPage::new();
    page.add(&hero(ctx, &job, &chosen_icon));
    if let Some(recipe) = &job.recipe {
        page.add(&recipe_group(recipe));
        // Downloaded into the cache: always moved from there, never copied.
        form.action.set_visible(false);
    }

    let is_appimage = matches!(info.kind, Kind::AppImage | Kind::AppImageLegacy);
    let guessed_from = if addition.folder { "the folder's name" } else { "the file name" };
    let app = adw::PreferencesGroup::builder()
        .title("App")
        .description(if job.recipe.is_some() {
            format!("From the recipe, where it says. Anything else is guessed from {guessed_from}.")
        } else if is_appimage {
            format!("Read from inside the AppImage, where it had them. Anything else is guessed from {guessed_from}.")
        } else {
            format!("Programs and scripts don't carry details about themselves, so these are guessed from {guessed_from}.")
        })
        .build();
    // Only a folder with more than one program has a choice.
    form.program.set_visible(addition.programs.len() > 1);
    app.add(&form.program);
    // A new version goes into its app, whatever its name.
    form.name.set_sensitive(job.target == Target::NewApp);
    app.add(&form.name);
    app.add(&form.version);
    // Only AppImages have one; it's how new versions are recognised. Hidden
    // rather than left out, so it stays alive (see `Form`).
    form.app_id.set_visible(is_appimage);
    app.add(&form.app_id);
    app.add(&form.homepage);
    page.add(&app);

    page.add(&extras_group(&form, &addition));

    let updates = adw::PreferencesGroup::builder()
        .title("Updates")
        .description(
            "Where new versions are published. With a GitHub repository, its page in the Library can check for \
             and install the latest release. The pattern picks the release's file, with * for the version.",
        )
        .build();
    updates.add(&form.source);
    updates.add(&form.pattern);
    updates.add(&form.auto_update);
    page.add(&updates);

    let options = adw::PreferencesGroup::builder()
        .title("Options")
        .description(widgets::RUN_IN_AND_LAUNCH_OPTIONS)
        .build();
    form.location.add_suffix(&form.reset_location);
    form.location.add_suffix(&form.choose_location);
    form.show_location(ctx, &job);
    options.add(&form.location);
    options.add(&form.executable);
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

    // A new app with its files coming along into its data folder will look
    // for them in the folder it's started in.
    if job.target == Target::NewApp && form.places().contains(&Place::Data) {
        form.run_in_data();
    }

    // Re-plan on every change.
    let refresh = || glib::clone!(#[weak] form, #[strong] ctx, #[strong] job, move || form.refresh(&ctx, &job));
    for row in form.entries() {
        let refresh = refresh();
        row.connect_changed(move |_| refresh());
    }
    let changed = refresh();
    form.executable.connect_active_notify(move |_| changed());
    for row in [&form.auto_update, &form.limit, &form.action, &form.run_in] {
        let refresh = refresh();
        row.connect_selected_notify(move |_| refresh());
    }
    let changed = refresh();
    form.keep.connect_value_notify(move |_| changed());
    for row in form.extra_rows() {
        let refresh = refresh();
        row.connect_selected_notify(glib::clone!(
            #[weak] form,
            move |row| {
                if Place::ALL.get(row.selected() as usize) == Some(&Place::Data) {
                    form.run_in_data();
                }
                refresh();
            }
        ));
    }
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
                        None => ctx.state.borrow().overridable.install_location.clone(),
                    };
                    let Some(path) = crate::moving::choose_folder(&ctx, "Keep It In", &start).await else { return };
                    let runs_programs = files::can_run_programs(&path).map_err(|e| e.to_string());
                    let library = ctx.state.borrow().overridable.install_location.clone();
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
            let items = job.addition.items(&job.program(), &form.places(), &plan.core_folder(), &plan.data_folder());
            added.set(true);
            let icon = chosen_icon.borrow().clone();
            on_add(Chosen { plan, info: job.info(), action: form.drop_action(), icon, items });
            form.dialog.close();
        }
    ));
    form.add.connect_activated(glib::clone!(#[strong] submit, move |_| submit()));
    for row in form.entries() {
        row.connect_entry_activated(glib::clone!(#[strong] submit, move |_| submit()));
    }
    form.dialog.connect_closed(move |_| on_closed(added.get()));

    form.refresh(ctx, &job);
    form.dialog.present(Some(&ctx.window));
    form.name.grab_focus();
}

/// "Next to It" (for a file) or "In the Folder": a row for each extra,
/// choosing whether it stays, comes with the version, or goes into the
/// app's data folder. Hidden if there's nothing.
fn extras_group(form: &Form, addition: &Addition) -> adw::PreferencesGroup {
    let shared = "“This version” is for files it comes with: each version has its own. “App data” is for files it \
                  makes or keeps: shared by every version, and kept through updates.";
    let (title, description) = if addition.folder {
        ("In the Folder", format!("What's in {} along with the program. {shared}", addition.name()))
    } else {
        let folder = addition.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        ("Next to It", format!("Other things in {folder}. Bring along anything that belongs with it. {shared}"))
    };
    let group = adw::PreferencesGroup::builder().title(title).description(description).build();
    for extra in &addition.extras {
        let labels = Place::ALL.map(Place::label);
        let selected = Place::ALL.iter().position(|p| *p == extra.suggested).unwrap_or(0);
        let row = combo_row(&extra.name, &labels, selected, |_| true);
        row.set_use_markup(false); // names may contain "&" or "<"
        row.set_subtitle(if extra.folder { "Folder" } else { "File" });
        form.extras.append(&row);
    }
    group.add(&form.extras);
    group.set_visible(!addition.extras.is_empty());
    group
}

impl Form {
    fn entries(&self) -> [&adw::EntryRow; 7] {
        [&self.name, &self.version, &self.app_id, &self.homepage, &self.source, &self.pattern, &self.launch]
    }

    fn extra_rows(&self) -> Vec<adw::ComboRow> {
        (0..).map_while(|i| self.extras.row_at_index(i)).filter_map(|row| row.downcast::<adw::ComboRow>().ok()).collect()
    }

    /// The place chosen for each extra, in order.
    fn places(&self) -> Vec<Place> {
        self.extra_rows().iter().map(|row| Place::ALL.get(row.selected() as usize).copied().unwrap_or(Place::Leave)).collect()
    }

    /// Run it in its data folder, if it's set to the home folder (the
    /// default): where files brought along into the data folder will be.
    fn run_in_data(&self) {
        if RunIn::ALL.get(self.run_in.selected() as usize) == Some(&RunIn::Home) {
            self.run_in.set_selected(RunIn::ALL.iter().position(|r| *r == RunIn::Data).unwrap_or(0) as u32);
        }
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
        let update_strategy = (self.auto_update.selected() as usize).checked_sub(1).and_then(|i| UpdateStrategy::ALL.get(i)).copied();
        Ok(Details {
            name: name?,
            version: version?,
            app_id: optional(&self.app_id),
            // Any page of a GitHub repository means the repository, so a
            // pasted link to its Releases page works too.
            source_url: optional(&self.source).map(|url| github_repo(&url).unwrap_or(url)),
            asset_pattern: optional(&self.pattern),
            homepage_url: optional(&self.homepage),
            executable: self.executable.is_active(),
            overrides: Some(Overrides {
                // Set by `evaluate`, from the job.
                install_location: None,
                update_strategy,
                version_limit: shown_version_limit(&self.limit, &self.keep),
            }),
            run_in: RunIn::ALL.get(self.run_in.selected() as usize).copied(),
            launch_options: launch_check.map(|()| Some(launch_options))?,
        })
    }

    fn drop_action(&self) -> DropAction {
        // (Hidden, and moving, for a download: see `show`.)
        if !self.action.is_visible() {
            return DropAction::Move;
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
        let own = job.location.borrow();
        if let (Some(own), Some(overrides)) = (own.as_ref(), details.overrides.as_mut()) {
            overrides.install_location = Some(own.path.clone());
        }
        let state = ctx.state.borrow();
        let info = job.info();
        let Some(plan) = state.plan_with(&info, &details, &job.target) else {
            return (None, "It isn't a program".into(), false);
        };
        let places = job.addition.places(&job.program(), &self.places());
        let (mut text, ok) = describe(&plan, self.drop_action(), &places);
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
                .and_then(|exe| state.limit_problem(exe, own_limit.unwrap_or(state.overridable.version_limit)))
        {
            return (Some(plan), problem, false);
        }
        // Nothing already in the app's data folder is ever replaced.
        let clashes = job.addition.clashes(&job.program(), &self.places(), &plan.data_folder());
        if !clashes.is_empty() {
            let names = clashes.iter().map(|name| format!("“{name}”")).collect::<Vec<_>>().join(", ");
            let problem = format!(
                "The app's data folder already has {names}. Leave {} where {} is, or move what's in the data folder \
                 out of the way first.",
                if clashes.len() == 1 { "it" } else { "them" },
                if clashes.len() == 1 { "it" } else { "each" },
            );
            return (Some(plan), problem, false);
        }
        (Some(plan), text, true)
    }

    /// Where it will go: the library folder, a folder chosen for it, or
    /// (for a new version) wherever its app is.
    fn show_location(&self, ctx: &Ctx, job: &Job) {
        let state = ctx.state.borrow();
        let library = || format!("Library folder ({})", home_relative(&state.overridable.install_location));
        let subtitle = match (&job.target, &*job.location.borrow()) {
            (Target::VersionOf(name), _) => match state.app(name).and_then(|exe| exe.overridable.install_location.as_deref()) {
                Some(location) => format!("With {name}'s other versions, in {}", home_relative(location)),
                None => format!("With {name}'s other versions, in the library folder"),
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
        // What holds the program goes with the version: no choice there.
        let program = job.program();
        for (row, extra) in self.extra_rows().iter().zip(&job.addition.extras) {
            let holds = job.addition.holds(extra, &program);
            row.set_sensitive(!holds);
            if holds {
                row.set_selected(Place::ALL.iter().position(|p| *p == Place::Version).unwrap_or(0) as u32);
            }
            row.set_subtitle(match (holds, extra.folder) {
                (true, _) => "Has the program in it, so it comes with the version",
                (false, true) => "Folder",
                (false, false) => "File",
            });
        }
        self.outcome.set_label(&text);
        if ok {
            self.outcome.remove_css_class("error");
        } else {
            self.outcome.add_css_class("error");
        }
        self.add.set_sensitive(ok);
    }
}

/// The app's icon (with a button to choose a different one), the dropped
/// file or folder's name, and what kind of program it is.
fn hero(ctx: &Ctx, job: &Job, chosen: &Rc<RefCell<Option<Vec<u8>>>>) -> adw::PreferencesGroup {
    let info = job.info();
    let mut facts = info.kind.label().to_string();
    if let Some(interpreter) = &info.interpreter {
        facts += &format!(" ({interpreter})");
    }
    facts = if job.addition.folder {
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
    hero.append(&icon_editor(ctx, &info, &job.target, chosen));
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
    if let Some(summary) = &info.meta.summary {
        hero.append(&gtk::Label::builder().label(summary).wrap(true).justify(gtk::Justification::Center).build());
    }
    let group = adw::PreferencesGroup::new();
    group.add(&hero);
    group
}

/// The icon the app will have (see `default_icon`), with a pencil button
/// for choosing another. A chosen one goes in `chosen`, and is saved once
/// the app is added.
fn icon_editor(ctx: &Ctx, info: &Rc<Inspection>, target: &Target, chosen: &Rc<RefCell<Option<Vec<u8>>>>) -> gtk::Overlay {
    // The same size as on an app's page, and in the Library's grid.
    let icon = gtk::Image::builder().pixel_size(grid_icon_size(&ctx.state.borrow())).build();
    let default = default_icon(ctx, info, target);
    show_icon(&icon, default.as_deref(), info.kind.icon_name());
    let editor = IconEditor::new(&icon, false);

    let actions = gio::SimpleActionGroup::new();
    let choose = gio::SimpleAction::new("choose", None);
    choose.connect_activate(glib::clone!(
        #[strong] ctx,
        #[strong] chosen,
        #[weak] icon,
        #[weak] editor,
        move |_, _| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] chosen,
                async move {
                    let Some(image) = choose_icon_image(&ctx).await else { return };
                    show_icon(&icon, Some(&image), "image-missing");
                    chosen.replace(Some(image));
                    editor.set_custom(true);
                }
            ));
        }
    ));
    actions.add_action(&choose);
    let reset = gio::SimpleAction::new("reset", None);
    let fallback = info.kind.icon_name();
    reset.connect_activate(glib::clone!(
        #[strong] chosen,
        #[weak] icon,
        #[weak] editor,
        move |_, _| {
            chosen.replace(None);
            show_icon(&icon, default.as_deref(), fallback);
            editor.set_custom(false);
        }
    ));
    actions.add_action(&reset);
    editor.overlay.insert_action_group("icon", Some(&actions));
    editor.overlay
}

/// The icon the app gets if none is chosen in the form: for a new version,
/// the icon chosen for its app before, if one was (it covers every
/// version); else the file's own, if it has one.
fn default_icon(ctx: &Ctx, info: &Inspection, target: &Target) -> Option<Vec<u8>> {
    let state = ctx.state.borrow();
    let app_folder = match target {
        Target::NewApp => None,
        Target::VersionOf(name) => state.app_folder(name),
    };
    let chosen_before = app_folder.and_then(|folder| files::find_icon(&folder)).and_then(|path| std::fs::read(path).ok());
    chosen_before.or_else(|| info.meta.icon.as_ref().map(|icon| icon.0.clone()))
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

/// What adding a planned file (and its extras, going to `places`) will do,
/// and whether it can be added at all.
fn describe(plan: &Plan, action: DropAction, places: &[Place]) -> (String, bool) {
    let name = &plan.entry.display_name;
    let version = &plan.version().version_name;
    let verb = match action {
        DropAction::Copy => "copied",
        DropAction::Move => "moved",
    };
    let folder = home_relative(&plan.core_folder());
    let count = |place| places.iter().filter(|p| **p == place).count();
    let (to_version, to_data) = (count(Place::Version), count(Place::Data));
    let what = if to_version > 0 || plan.version().file_name.contains('/') { "Its files" } else { "Its file" };
    let mut destination = format!("{what} will be {verb} to {folder}.");
    if to_data > 0 {
        let things = if to_data == 1 { "1 thing" } else { &format!("{to_data} things") };
        destination += &format!(" {things} will go into the app's data folder.");
    }
    match &plan.outcome {
        Outcome::NewExecutable => (format!("Adds “{name}” {version} to the library as a new app. {destination}"), true),
        Outcome::Active => (
            format!("Adds version {version} to “{name}”, which is already in the library, as its active version. {destination}"),
            true,
        ),
        Outcome::NotActive { active } => (
            format!("Adds version {version} to “{name}”, which is already in the library. {active} stays its active version. {destination}"),
            true,
        ),
        Outcome::AlreadyKnown
        | Outcome::BelongsTo { .. }
        | Outcome::DifferentApp { .. }
        | Outcome::DifferentType { .. }
        | Outcome::AppGone => {
            let name = match &plan.target {
                Target::VersionOf(name) => name,
                Target::NewApp => name,
            };
            (refusal_text(&plan.outcome, name, version), false)
        }
        Outcome::AtLimit { limit, pinned } => {
            let why = match pinned {
                Some(pinned) => format!("{pinned} is pinned and is the oldest"),
                None => format!("{version} is older than all of them"),
            };
            (
                format!(
                    "“{name}” already has {limit} versions, its limit, and {why}. To add this one, raise its \
                     version limit above, or remove a version on its page in the Library."
                ),
                false,
            )
        }
        Outcome::NameTaken => (
            format!(
                "An app named “{name}” is already in the library. To add this as a separate app, choose another \
                 name. If it's a new version of “{name}”, drop it on that app's page instead."
            ),
            false,
        ),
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
    let name = match &plan.target {
        Target::VersionOf(name) => name,
        Target::NewApp => &plan.entry.display_name,
    };
    Some((heading, refusal_text(&plan.outcome, name, &plan.version().version_name)))
}

/// The explanation for an outcome that refuses a file (see `refusal`).
/// `name`: the app it was meant for.
pub fn refusal_text(outcome: &Outcome, name: &str, version: &str) -> String {
    match outcome {
        Outcome::BelongsTo { app } => format!(
            "“{app}” is already in the library, and this file is a version of it. To add it as a new version, \
             drop it on the app's page instead."
        ),
        Outcome::DifferentApp { other: Some(other) } => format!(
            "This file is “{other}”, not “{name}”. To add it as a new version of “{other}”, drop it on that \
             app's page instead."
        ),
        Outcome::DifferentApp { other: None } => format!(
            "This file isn't a version of “{name}”: its app ID or where it's released is different. To add it \
             as a new app, drop it on the Library instead."
        ),
        Outcome::DifferentType { file, app } => format!(
            "This file is {}, but “{name}” is {}, so it isn't a version of it. To add it as a new app, drop it \
             on the Library instead.",
            file.in_sentence(),
            app.in_sentence()
        ),
        Outcome::AppGone => format!("“{name}” is no longer in the library."),
        _ => format!("“{name}” {version} is already in the library."),
    }
}

