//! The Recent tab: files dropped onto the window, one row each, newest
//! first, showing what each one is and how adding it to the library went.
//! Each program waits its turn for the Add to Library form (`form`)
//! before anything is copied or moved.
//! Also `install`, which puts a planned program into the library (through
//! `ops::install`, as the command line and downloaded updates do) and says
//! how it went in the window.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::addition::Addition;
use super::form;
use crate::files::Item;
use crate::inspect::Inspection;
use crate::recipe::Recipe;
use crate::state::{AddAction, Outcome, Plan, Target};
use crate::widgets::{self, file_icon};
use crate::{Ctx, ops};

/// Dropped programs waiting for their Add to Library form (or for the
/// error saying why they can't be added). These are shown one at a time,
/// in the order the files were dropped.
#[derive(Default)]
pub struct Waiting {
    queue: VecDeque<Dropped>,
    /// A form is open now; the next waits until it closes.
    showing: bool,
    /// How many recipes' apps are downloading, each to have a form next.
    downloading: usize,
}

impl Waiting {
    /// Whether a form is open, or more are to come.
    fn busy(&self) -> bool {
        self.showing || !self.queue.is_empty() || self.downloading > 0
    }
}

/// A recipe's app downloading (see `Waiting::downloading`), while it lasts.
struct Downloading(Rc<RefCell<Waiting>>);

impl Downloading {
    fn start(waiting: &Rc<RefCell<Waiting>>) -> Self {
        waiting.borrow_mut().downloading += 1;
        Downloading(waiting.clone())
    }
}

impl Drop for Downloading {
    fn drop(&mut self) {
        self.0.borrow_mut().downloading -= 1;
    }
}

/// What to do once a dropped file's install ends: hears its outcome
/// (`None`: it couldn't be copied or moved) and the last status, which
/// says how it went.
pub type OnDone = Rc<dyn Fn(Option<&Outcome>, &str)>;

/// A dropped program (and what came with it), with its row in Recent.
#[derive(Clone)]
struct Dropped {
    row: StatusRow,
    // `Rc`: these are shared by the form, the install and the row's "Add…" button.
    addition: Rc<Addition>,
    /// Its likeliest program (the form can choose another).
    info: Rc<Inspection>,
    /// A new app, or a new version of the app whose page it was dropped on.
    target: Target,
    /// For a file dropped on an app's page: to show how it went there.
    on_done: Option<OnDone>,
    /// The recipe it was downloaded for, which fills in its form.
    recipe: Option<Rc<Recipe>>,
}

/// Add what was dropped (or chosen, or pasted) together, with a row for it
/// in Recent: one app's files, which wait their turn for the Add to Library
/// form (see `queue`). Unless every one is a recipe: then each is an app of
/// its own, downloaded first (see `add_recipe`). `target` is where they
/// were dropped; see [`Target`].
pub fn add_files(ctx: &Ctx, files: &[gio::File], target: Target, on_done: Option<OnDone>) {
    let list = &ctx.recent;
    // Local files have a path; things dragged from elsewhere (e.g. a browser) may only have a URI.
    let paths: Option<Vec<PathBuf>> = files.iter().map(|file| file.path()).collect();
    let Some(paths) = paths else {
        let uri = files.iter().find(|file| file.path().is_none()).map(|file| file.uri().to_string()).unwrap_or_default();
        list.prepend(&simple_row(&uri, "Not added: not a local file", "dialog-question-symbolic"));
        ctx.toast("Only files on this computer can be added");
        return;
    };
    if paths.is_empty() {
        return;
    }
    let recipes: Vec<_> = paths.iter().map(|path| Recipe::read_file(path)).collect();
    if !recipes.iter().all(Option::is_some) {
        // Recipes among other files are just files, like the rest.
        return queue(ctx, paths, target, on_done, None);
    }
    for (path, recipe) in paths.iter().zip(recipes.into_iter().flatten()) {
        let shown = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let problem = match (recipe, &target) {
            (Ok(recipe), Target::NewApp) => {
                add_recipe(ctx, recipe);
                continue;
            }
            (Ok(_), Target::VersionOf(_)) => "Recipes add new apps: drop it on the Library page instead".to_string(),
            (Err(problem), _) => problem,
        };
        list.prepend(&simple_row(&shown, &format!("Not added: {problem}"), "text-x-generic"));
        ctx.toast(&format!("{shown} wasn't added: {problem}"));
    }
}

/// Inspect one app's files (or folder, or archive: unpacked first) and
/// queue them for the Add to Library form, with a row in Recent.
fn queue(ctx: &Ctx, paths: Vec<PathBuf>, target: Target, on_done: Option<OnDone>, recipe: Option<Rc<Recipe>>) {
    if let [archive] = &paths[..]
        && crate::archive::format_of(archive).is_some()
    {
        let row = simple_row(&archive.display().to_string(), "Unpacking…", "package-x-generic-symbolic");
        ctx.recent.prepend(&row);
        glib::spawn_future_local(glib::clone!(
            #[strong] ctx,
            async move {
                // Its form is to come: until then the Library waits for it
                // (see `show_in_library`).
                let _unpacking = Downloading::start(&ctx.waiting);
                let status = |status: &str| row.set_subtitle(&format!("{}\n{status}", paths[0].display()));
                let addition = ops::addition_for(&paths, status).await;
                ctx.recent.remove(&row);
                queue_addition(&ctx, &paths, addition, target, on_done, recipe);
            }
        ));
        return;
    }
    queue_addition(ctx, &paths, Addition::new(&paths), target, on_done, recipe);
}

/// `queue`, once what's given has been looked at (`addition`).
fn queue_addition(ctx: &Ctx, paths: &[PathBuf], addition: Result<Addition, String>, target: Target, on_done: Option<OnDone>, recipe: Option<Rc<Recipe>>) {
    let list = &ctx.recent;
    let addition = match addition {
        Ok(addition) => addition,
        Err(problem) => {
            let shown = match paths {
                [one] => one.display().to_string(),
                [first, ..] => format!("{} and {} more", first.display(), paths.len() - 1),
                [] => String::new(),
            };
            let icon = if matches!(paths, [one] if one.is_dir()) { "folder" } else { "text-x-generic" };
            list.prepend(&simple_row(&shown, &format!("Not added: {problem}"), icon));
            ctx.toast(&format!("Not added: {problem}"));
            return;
        }
    };
    let mut info = match addition.program(&addition.programs[0]) {
        Ok(info) => info,
        Err(e) => {
            addition.discard();
            list.prepend(&simple_row(&addition.source(), &format!("Can't read: {e}"), "dialog-error-symbolic"));
            ctx.toast(&format!("Couldn't read {}: {e}", addition.programs[0]));
            return;
        }
    };
    // Downloaded for a recipe: named as it says, versioned like its release.
    if let Some(recipe) = &recipe {
        recipe.apply_to_file(&mut info);
    }

    let row = StatusRow::new(&info, &addition);
    list.prepend(&row.row);
    row.set_status("Waiting for its details to be checked…");
    let dropped = Dropped { row, addition: Rc::new(addition), info: Rc::new(info), target, on_done, recipe };
    ctx.waiting.borrow_mut().queue.push_back(dropped);
    show_next(ctx);
}

/// Add an app from a recipe: download its latest release, then fill in
/// its Add to Library form from the recipe. Shown in Recent as it goes.
pub fn add_recipe(ctx: &Ctx, mut recipe: Recipe) {
    let row = simple_row(&recipe.title(), &format!("{}\nFinding its latest release…", recipe.source_url), "folder-download-symbolic");
    ctx.recent.prepend(&row);
    let status = glib::clone!(#[weak] row, #[strong] recipe, move |status: &str| {
        row.set_subtitle(&format!("{}\n{status}", recipe.source_url));
    });
    // Already in the library (from the same repository): nothing to download.
    let existing = ops::added_from(&ctx.store.state.borrow(), &recipe);
    if let Some(existing) = existing {
        let problem = format!("It's already in the library, as {existing}");
        status(&format!("Not added: {problem}"));
        ctx.toast(&format!("{} wasn't added: {problem}", recipe.title()));
        return;
    }
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        async move {
            // Its form is to come: until it's queued (or this fails), so
            // the Library waits for it (see `show_in_library`).
            let _downloading = Downloading::start(&ctx.waiting);
            // (Its icon is shown in the form, or why it couldn't be fetched.)
            let path = match ops::fetch_recipe(&mut recipe, &status).await {
                Ok(path) => path,
                Err(problem) => {
                    status(&format!("Not added: {problem}"));
                    ctx.toast(&format!("Couldn't add {}: {problem}", recipe.title()));
                    return;
                }
            };
            // From here it's like any dropped file, with a row of its own.
            ctx.recent.remove(&row);
            queue(&ctx, vec![path], Target::NewApp, None, Some(Rc::new(recipe)));
        }
    ));
}

/// "Add from Recipe…": paste a recipe (already there, if the clipboard
/// has one) or open a recipe file, then add its app (`on_recipe`).
pub fn ask_for_recipe(ctx: &Ctx, on_recipe: impl Fn(Recipe) + 'static) {
    let text = gtk::TextView::builder()
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .accepts_tab(false)
        .build();
    // (Taking whatever height the dialog has: see `present_roomy`.)
    let scrolled = gtk::ScrolledWindow::builder().child(&text).min_content_height(220).vexpand(true).css_classes(["card"]).build();
    let status = gtk::Label::builder().wrap(true).xalign(0.0).build();
    let open = gtk::Button::builder().label("_Open File…").use_underline(true).build();
    let add = gtk::Button::builder().label("_Add").use_underline(true).css_classes(["suggested-action"]).sensitive(false).build();
    let buttons = gtk::Box::builder().spacing(12).halign(gtk::Align::End).build();
    buttons.append(&open);
    buttons.append(&add);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(
                "Paste the recipe an app's publisher shares (JSON saying where its releases are, “sourceUrl”: a GitHub or Codeberg repository, an update feed or a zsync file), or \
                 open one. Its latest release is downloaded, and the Add to Library form is filled in from it.",
            )
            .wrap(true)
            .xalign(0.0)
            .build(),
    );
    content.append(&scrolled);
    content.append(&status);
    content.append(&buttons);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&content));
    // The folder of the recipe file opened, if one was: its `iconUrl` may be
    // a path relative to it (see `Recipe::in_folder`).
    let folder: Rc<RefCell<Option<std::path::PathBuf>>> = Rc::default();
    let dialog = adw::Dialog::builder().title("Add from Recipe").child(&toolbar).build();

    // Say whether what's there can be used, as it's typed or pasted.
    let check = glib::clone!(#[weak] status, #[weak] add, move |buffer: &gtk::TextBuffer| {
        let json = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let result = (!json.trim().is_empty()).then(|| Recipe::parse(&json));
        add.set_sensitive(matches!(result, Some(Ok(_))));
        status.set_css_classes(match &result {
            Some(Err(_)) => &["error"],
            _ => &["dim-label"],
        });
        status.set_label(&match result {
            None => "Paste a recipe, or open a recipe file".to_string(),
            Some(Ok(recipe)) => format!("{}, from {}", recipe.title(), recipe.source_url),
            Some(Err(problem)) => problem,
        });
    });
    check(&text.buffer());
    text.buffer().connect_changed(check);

    // Start with the clipboard's recipe, if it has one.
    glib::spawn_future_local(glib::clone!(
        #[strong] ctx,
        #[weak] text,
        async move {
            if let Ok(Some(clipboard)) = ctx.window.clipboard().read_text_future().await
                && clipboard.trim_start().starts_with('{')
                && text.buffer().char_count() == 0
            {
                text.buffer().set_text(&clipboard);
            }
        }
    ));
    open.connect_clicked(glib::clone!(
        #[strong] ctx,
        #[weak] text,
        #[strong] folder,
        move |_| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[weak] text,
                #[strong] folder,
                async move {
                    let chooser = gtk::FileDialog::builder().title("Open Recipe").build();
                    let Ok(file) = chooser.open_future(Some(&ctx.window)).await else { return };
                    match file.load_contents_future().await {
                        Ok((bytes, _)) => {
                            folder.replace(file.parent().and_then(|parent| parent.path()));
                            text.buffer().set_text(&String::from_utf8_lossy(&bytes));
                        }
                        Err(e) => ctx.toast(&format!("Couldn't open it: {}", e.message())),
                    }
                }
            ));
        }
    ));
    add.connect_clicked(glib::clone!(
        #[weak] dialog,
        #[weak] text,
        #[strong] folder,
        move |_| {
            let buffer = text.buffer();
            let Ok(mut recipe) = Recipe::parse(&buffer.text(&buffer.start_iter(), &buffer.end_iter(), false)) else { return };
            if let Some(folder) = &*folder.borrow() {
                recipe = recipe.in_folder(folder);
            }
            dialog.close();
            on_recipe(recipe);
        }
    ));
    widgets::present_roomy(&dialog, ctx, 560);
    text.grab_focus();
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
    let Dropped { row, addition, info, target, on_done, recipe } = dropped.clone();
    // Done showing this one: on to the next.
    let next = glib::clone!(#[strong] ctx, move || {
        ctx.waiting.borrow_mut().showing = false;
        show_next(&ctx);
    });

    // Planned now, not on dropping: the library may have changed since.
    let refused = {
        let state = ctx.store.state.borrow();
        let mut details = state.details(&info, &target);
        if let Some(recipe) = &recipe {
            recipe.apply(&mut details);
        }
        let plan = state.plan_with(&info, &details, &target);
        plan.as_ref().and_then(form::refusal)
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
    form::show(
        ctx,
        addition.clone(),
        info,
        target,
        recipe.clone(),
        glib::clone!(
            #[strong] ctx,
            #[strong] row,
            #[strong] recipe,
            move |chosen: form::Chosen| {
                // Run the copy without blocking the window. `spawn_future_local`
                // runs this `async` block on GTK's main loop; each `.await` lets
                // the UI keep working until the copy has made progress.
                glib::spawn_future_local(glib::clone!(
                    #[strong] ctx,
                    #[strong] row,
                    #[strong] addition,
                    #[strong] on_done,
                    #[strong] recipe,
                    async move {
                        let form::Chosen { mut plan, info, action, icon, icon_url_to_retry, items } = chosen;
                        // (Tried again later: see `ops::restore_icons`.)
                        if icon_url_to_retry.is_some() {
                            plan.entry.icon_url = icon_url_to_retry;
                        }
                        addition.stamp(&mut plan);
                        if let Some(recipe) = &recipe {
                            recipe.stamp(&mut plan);
                        }
                        let name = plan.entry.name.clone();
                        let last = RefCell::new(String::new());
                        let status = |status: &str| {
                            row.set_status(status);
                            last.replace(status.to_string());
                        };
                        let outcome = install(&ctx, &info, plan, &items, addition.moves_files(action), status).await;
                        match outcome {
                            Some(Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. }) => addition.tidy_up(action),
                            _ => addition.discard(),
                        }
                        // (A new app starts with the icon theme's, else its own.)
                        if let Some(Outcome::NewApp | Outcome::Active | Outcome::NotActive { .. }) = &outcome
                            && !(icon == ops::IconChoice::Theme && outcome == Some(Outcome::NewApp))
                        {
                            set_icon(&ctx, &name, icon);
                        }
                        if outcome == Some(Outcome::NewApp) {
                            show_in_library(&ctx);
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

/// Once a new app is in the library, go to the Library to show it there:
/// unless there are more forms to fill in (or recipes downloading, each to
/// have one), anything is still being added, or the user has gone
/// elsewhere since (an app's page, say).
fn show_in_library(ctx: &Ctx) {
    let on_recent = ctx.views.visible_child_name().as_deref() == Some("recent")
        && ctx.nav.visible_page().and_then(|page| page.tag()).as_deref() == Some("main");
    if on_recent && !ctx.waiting.borrow().busy() && ctx.store.installing.get() == 0 && ctx.window.visible_dialog().is_none() {
        ctx.views.set_visible_child_name("library");
    }
}

/// Give the app the icon chosen in the form (the same as choosing it on
/// its page), now that it's in the library: saying only what went wrong.
fn set_icon(ctx: &Ctx, name: &str, icon: ops::IconChoice) {
    match ops::set(&mut ctx.store.state.borrow_mut(), Some(name), ops::Setting::Icon(icon)) {
        Ok(done) => {
            for problem in done.problems {
                ctx.toast(&problem);
            }
        }
        Err(why) => ctx.toast(&format!("Couldn't give “{name}” the icon chosen: {why}")),
    }
    ctx.library.refresh(ctx);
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
/// it, the program included) into the library, and record it there (see
/// `ops::install`). `status` hears how it's going and how it ended.
/// Returns the outcome, or `None` if the files couldn't be copied or moved.
pub async fn install(ctx: &Ctx, info: &Inspection, plan: Plan, items: &[Item], action: AddAction, status: impl Fn(&str)) -> Option<Outcome> {
    let name = plan.entry.name.clone();
    let version = plan.version().version_name.clone();
    let result = ops::install(&ctx.store, info, plan, items, action, &status).await;
    let ops::Installed { outcome, done, .. } = match result {
        Ok(installed) => installed,
        Err(why) => {
            status(&why);
            return None;
        }
    };
    // What's worth a toast, besides the status in its row.
    match &outcome {
        Outcome::NotActive { active } => ctx.toast(&format!("“{name}” {version} was added, but {active} is still the active version")),
        refusing @ (Outcome::AtLimit { .. }
        | Outcome::NameTaken
        | Outcome::BelongsTo { .. }
        | Outcome::DifferentApp { .. }
        | Outcome::DifferentType { .. }
        | Outcome::AppGone) => {
            ctx.toast(&ops::refused(refusing, &name, &version, Some(ops::Via::Window)).unwrap_or_default());
        }
        Outcome::NewApp | Outcome::Active | Outcome::AlreadyKnown => {}
    }
    status(&done.message);
    ctx.report(Ok(done));
    ctx.library.refresh(ctx);
    Some(outcome)
}

/// A row describing a dropped file, whose last subtitle line is a status
/// that can change ("Copying… 40%", "Added to the library", ...).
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
        lines.push(addition.source());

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
