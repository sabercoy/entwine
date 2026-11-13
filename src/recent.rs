//! The Recent tab: files dropped onto the window, one row each, newest
//! first, showing what each one is and how adding it to the library went.
//! Each program waits its turn for the Add to Library form (`add_form`)
//! before anything is copied or moved.
//! Also `install`, the step that puts a file into the library, which
//! downloaded updates go through too.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::adding::Addition;
use crate::files::Item;
use crate::inspect::Inspection;
use crate::state::{DropAction, Outcome, Plan, Target};
use crate::widgets::file_icon;
use crate::{Ctx, add_form, files};

/// Counts as a running install for as long as it exists. Rust drops it
/// (calling `drop` below) when it goes out of scope, however the install
/// ends — finished, failed or returned early — so the count can't get stuck.
struct Installing(Rc<Cell<usize>>);

impl Installing {
    fn start(ctx: &Ctx) -> Self {
        ctx.installing.set(ctx.installing.get() + 1);
        Installing(ctx.installing.clone())
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// Dropped programs waiting for their Add to Library form (or for the
/// error saying why they can't be added). These are shown one at a time,
/// in the order the files were dropped.
#[derive(Default)]
pub struct Waiting {
    queue: VecDeque<Dropped>,
    /// A form is open now; the next waits until it closes.
    showing: bool,
}

/// What to do once a dropped file's install ends: hears its outcome
/// (`None`: it couldn't be copied or moved) and the last status, which
/// says how it went.
pub type OnDone = Rc<dyn Fn(Option<&Outcome>, &str)>;

/// A dropped program, with its row in Recent.
#[derive(Clone)]
struct Dropped {
    row: StatusRow,
    // `Rc`: these are shared by the form, the install and the row's "Add…" button.
    addition: Rc<Addition>,
    /// Its likeliest program (the form can choose another, for a folder).
    info: Rc<Inspection>,
    /// A new app, or a new version of the app whose page it was dropped on.
    target: Target,
    /// For a file dropped on an app's page: to show how it went there.
    on_done: Option<OnDone>,
}

/// Inspect a dropped file and show a row for it in Recent. If it's a
/// program, it waits its turn for the Add to Library form. `target` is
/// where it was dropped; see [`Target`].
pub fn add_file(ctx: &Ctx, file: &gio::File, target: Target, on_done: Option<OnDone>) {
    let list = &ctx.recent;
    // Local files have a path; things dragged from elsewhere (e.g. a browser) may only have a URI.
    let Some(path) = file.path() else {
        list.prepend(&simple_row(&file.uri(), "Not a local file", "dialog-question-symbolic"));
        ctx.toast("Only files on this computer can be added");
        return;
    };
    let shown = path.display().to_string();
    let can_t_read = |e: std::io::Error| {
        list.prepend(&simple_row(&shown, &format!("Can't read: {e}"), "dialog-error-symbolic"));
        ctx.toast(&format!("Couldn't read {shown}: {e}"));
    };
    let addition = match Addition::new(&path) {
        Ok(Some(addition)) => addition,
        Ok(None) => {
            let (what, icon) = if path.is_dir() { ("No program in this folder", "folder") } else { ("Not a program", "text-x-generic") };
            list.prepend(&simple_row(&shown, &format!("Not added to library: {}", what.to_lowercase()), icon));
            ctx.toast(&format!("{what}, so {} wasn't added", path.file_name().unwrap_or_default().to_string_lossy()));
            return;
        }
        Err(e) => return can_t_read(e),
    };
    let info = match addition.program(&addition.programs[0]) {
        Ok(info) => info,
        Err(e) => return can_t_read(e),
    };

    let row = StatusRow::new(&info, &addition);
    list.prepend(&row.row);
    row.set_status("Waiting for its details to be checked…");
    ctx.waiting.borrow_mut().queue.push_back(Dropped { row, addition: Rc::new(addition), info: Rc::new(info), target, on_done });
    show_next(ctx);
}

/// Ask for files to add, with the file chooser: the way to add an app or
/// a version without dragging. Starts in Downloads, where new apps usually
/// are. Empty if cancelled.
pub async fn choose_files(ctx: &Ctx, title: &str) -> Vec<gio::File> {
    let chooser = gtk::FileDialog::builder().title(title).accept_label("_Add").build();
    if let Some(downloads) = glib::user_special_dir(glib::UserDirectory::Downloads) {
        chooser.set_initial_folder(Some(&gio::File::for_path(downloads)));
    }
    // Cancelling the chooser counts as an error: nothing to add then.
    let Ok(files) = chooser.open_multiple_future(Some(&ctx.window)).await else { return Vec::new() };
    files.iter::<gio::File>().filter_map(Result::ok).collect()
}

/// Open the next waiting file's form, unless one is open already. A file
/// that can't be added wherever it was dropped gets an error instead.
fn show_next(ctx: &Ctx) {
    // Take what's needed and let go of `waiting` before showing anything:
    // the form's handlers borrow it again.
    let next = {
        let mut waiting = ctx.waiting.borrow_mut();
        if waiting.showing {
            return;
        }
        let next = waiting.queue.pop_front();
        waiting.showing = next.is_some();
        next
    };
    let Some(dropped) = next else { return };
    let Dropped { row, addition, info, target, on_done } = dropped.clone();
    // Done showing this one: on to the next.
    let next = glib::clone!(#[strong] ctx, move || {
        ctx.waiting.borrow_mut().showing = false;
        show_next(&ctx);
    });

    // Planned now, not on dropping: the library may have changed since.
    let refused = {
        let state = ctx.state.borrow();
        let plan = state.plan_with(&info, &state.details(&info, &target), &target);
        plan.as_ref().and_then(add_form::refusal)
    };
    if let Some((heading, body)) = refused {
        row.set_status(&format!("Not added: {body}"));
        let dialog = adw::AlertDialog::new(Some(heading), Some(&body));
        dialog.add_response("ok", "_OK");
        dialog.connect_closed(move |_| next());
        dialog.present(Some(&ctx.window));
        return;
    }

    row.set_status("Checking its details…");
    add_form::show(
        ctx,
        addition.clone(),
        info,
        target,
        glib::clone!(
            #[strong] ctx,
            #[strong] row,
            move |chosen: add_form::Chosen| {
                // Run the copy without blocking the window. `spawn_future_local`
                // runs this `async` block on GTK's main loop; each `.await` lets
                // the UI keep working until the copy has made progress.
                glib::spawn_future_local(glib::clone!(
                    #[strong] ctx,
                    #[strong] row,
                    #[strong] addition,
                    #[strong] on_done,
                    async move {
                        let add_form::Chosen { plan, info, action, icon, items } = chosen;
                        let name = plan.entry.display_name.clone();
                        let last = RefCell::new(String::new());
                        let status = |status: &str| {
                            row.set_status(status);
                            last.replace(status.to_string());
                        };
                        let outcome = install(&ctx, &info, plan, &items, action, status).await;
                        if outcome.is_some() && action == DropAction::Move {
                            addition.tidy_up();
                        }
                        if let Some(Outcome::NewExecutable | Outcome::Active | Outcome::NotActive { .. }) = outcome
                            && let Some(icon) = icon
                        {
                            save_chosen_icon(&ctx, &name, &icon);
                        }
                        if let Some(on_done) = on_done {
                            on_done(outcome.as_ref(), &last.borrow());
                        }
                    }
                ));
            }
        ),
        glib::clone!(
            #[strong] ctx,
            move |added| {
                if !added {
                    dropped.row.set_status("Not added: its details weren't confirmed");
                    offer_add(&ctx, &dropped);
                }
                next();
            }
        ),
    );
}

/// Save the icon chosen in the form as the app's own (in its folder, the
/// same as choosing one on its page), now that the app is in the library.
fn save_chosen_icon(ctx: &Ctx, name: &str, icon: &[u8]) {
    let folder = ctx.state.borrow().app_folder(name);
    let Some(folder) = folder else { return };
    match files::save_icon(&folder, icon) {
        Ok(()) => ctx.library.refresh(ctx),
        Err(e) => ctx.toast(&format!("Couldn't save the icon for {name}: {e}")),
    }
}

/// Add an "Add…" button to the row of a file whose form was closed, to
/// open the form again.
fn offer_add(ctx: &Ctx, dropped: &Dropped) {
    let button = gtk::Button::builder().label("Add…").valign(gtk::Align::Center).build();
    dropped.row.row.add_suffix(&button);
    button.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[strong] dropped,
        move |button| {
            dropped.row.row.remove(button);
            ctx.waiting.borrow_mut().queue.push_back(dropped.clone());
            show_next(&ctx);
        }
    ));
}

/// Copy or move a planned program (and `items`: everything that goes with
/// it, the program included) into the library, and record it there: the
/// part of adding that's the same for a drop and for an update. `status`
/// hears how it's going and how it ended. Returns the outcome, or `None`
/// if the files couldn't be copied or moved.
pub async fn install(ctx: &Ctx, info: &Inspection, plan: Plan, items: &[Item], action: DropAction, status: impl Fn(&str)) -> Option<Outcome> {
    let _installing = Installing::start(ctx);
    let name = plan.entry.display_name.clone();
    let version = plan.version().version_name.clone();
    let verb = match action {
        DropAction::Copy => "Copying",
        DropAction::Move => "Moving",
    };
    let version_folder = plan.version_folder();
    status(&format!("{verb} to {}…", version_folder.display()));
    let progress = |fraction: f64| status(&format!("{verb}… {:.0}%", fraction * 100.0));
    let program = plan.entry.executable.then_some(plan.destination.as_path());
    if let Err(e) = files::install(items, action, program, progress).await {
        status(&format!("{verb} failed: {e}"));
        return None;
    }
    let committed = ctx.state.borrow_mut().commit_plan(plan);

    // Keep each version's icon in its own folder, so switching versions
    // never means re-reading or replacing an icon.
    if matches!(committed.outcome, Outcome::NewExecutable | Outcome::Active | Outcome::NotActive { .. })
        && let Some(icon) = &info.meta.icon
        && let Err(e) = files::save_version_icon(&version_folder, &icon.0)
    {
        eprintln!("Couldn't save the icon for {name} {version}: {e}");
    }

    // Versions the version limit removed go to the Trash, not straight to deletion.
    let mut trashed = Vec::new();
    for folder in &committed.retired {
        match files::trash(folder) {
            Ok(()) => trashed.push(folder.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            Err(e) => ctx.toast(&format!("Couldn't move {} to Trash: {}", folder.display(), e.message())),
        }
    }

    let mut message = match &committed.outcome {
        Outcome::NewExecutable => format!("Added “{name}” {version} to library"),
        Outcome::Active => format!("Added version {version} of “{name}”, now the active version"),
        Outcome::NotActive { active } => {
            let pinned = ctx.state.borrow().app(&name).and_then(|exe| exe.pinned_version.clone());
            let why = if pinned.as_ref() == Some(active) { "it's pinned" } else { "it's newer" };
            ctx.toast(&format!("“{name}” {version} was added, but {active} is still the active version"));
            format!("Added version {version} of “{name}” · {active} is still the active version ({why})")
        }
        Outcome::AlreadyKnown => format!("Already in library: “{name}” {version}"),
        // Only if another install of the same app finished first; the copy
        // just installed has been retired to the Trash again.
        Outcome::AtLimit { limit, pinned } => {
            ctx.toast(&at_limit_toast(&name, &version, *limit));
            at_limit_status(&name, &version, *limit, pinned.as_deref())
        }
        Outcome::NameTaken => {
            ctx.toast(&name_taken_toast(&name));
            name_taken_status(&name)
        }
        // Only if the library changed while it was being installed; the
        // installed copy has been retired to the Trash again.
        Outcome::BelongsTo { .. } | Outcome::DifferentApp { .. } | Outcome::DifferentType { .. } | Outcome::AppGone => {
            let body = add_form::refusal_text(&committed.outcome, &name, &version);
            ctx.toast(&body);
            format!("Not added: {body}")
        }
    };
    if !trashed.is_empty() {
        message += &format!(" · moved {} to Trash", trashed.join(", "));
    }
    status(&message);
    ctx.save();
    ctx.library.refresh(ctx);
    Some(committed.outcome)
}

fn name_taken_status(name: &str) -> String {
    format!(
        "Not added: a different app named “{name}” is already in the library. \
         Choose another name for this one, or rename the existing app on its page in the Library."
    )
}

fn name_taken_toast(name: &str) -> String {
    format!("An app named “{name}” already exists. Choose another name, or rename the existing one.")
}

fn at_limit_status(name: &str, version: &str, limit: usize, pinned: Option<&str>) -> String {
    let why = match pinned {
        Some(pinned) => format!("{pinned} is pinned and is the oldest"),
        None => format!("{version} is older than all of them"),
    };
    format!(
        "Not added: “{name}” already has {limit} versions (its limit) and {why}. \
         Raise “Versions to keep” in Preferences or on the app's page, or remove a version in the Library, \
         then add it again."
    )
}

fn at_limit_toast(name: &str, version: &str, limit: usize) -> String {
    format!("“{name}” {version} not added: at its limit of {limit} versions. Raise the limit or remove a version.")
}

/// A row describing a dropped file, whose last subtitle line is a status
/// that can change ("Copying… 40%", "Added to library", ...).
#[derive(Clone)]
struct StatusRow {
    row: adw::ActionRow,
    details: String,
}

impl StatusRow {
    /// The row for `addition`, whose likeliest program is `info`.
    fn new(info: &Inspection, addition: &Addition) -> Self {
        let meta = &info.meta;

        let mut facts = vec![info.kind.label().to_string()];
        if let Some(interpreter) = &info.interpreter {
            facts[0] = format!("{} ({interpreter})", facts[0]);
        }
        if let Some(version) = &meta.version {
            facts.push(format!("version {version}"));
        }
        facts.push(glib::format_size(info.size).to_string());

        let mut lines = vec![facts.join(" · ")];
        if let Some(summary) = &meta.summary {
            lines.push(summary.clone());
        }
        if let Some(url) = meta.source_url.as_ref().or(meta.homepage_url.as_ref()) {
            lines.push(url.clone());
        }
        lines.push(addition.path.display().to_string());

        let image = file_icon(info, 32);
        let title = meta.name.clone().unwrap_or_else(|| addition.name());
        let details = lines.join("\n");
        StatusRow { row: make_row(&title, &details, &image), details }
    }

    fn set_status(&self, status: &str) {
        self.row.set_subtitle(&format!("{}\n{status}", self.details));
    }
}

fn simple_row(title: &str, subtitle: &str, icon_name: &str) -> adw::ActionRow {
    make_row(title, subtitle, &gtk::Image::from_icon_name(icon_name))
}

fn make_row(title: &str, subtitle: &str, image: &gtk::Image) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .use_markup(false) // file names may contain "&" or "<"
        .build();
    row.add_prefix(image);
    row
}
