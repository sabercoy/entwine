//! Entwine: a GTK 4 + libadwaita app that keeps a library of AppImages,
//! programs and scripts, added by dropping them onto its window.

mod add_form;
mod adding;
mod app_page;
mod appimage;
mod cli;
mod files;
mod inspect;
mod launch;
mod moving;
mod on_path;
mod library;
mod ops;
mod preferences;
mod recipe;
mod recent;
mod releases;
mod state;
mod schedule;
mod sync;
mod version;
mod widgets;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use library::Library;
use state::{State, Target};
use widgets::scrolled_list;

const APP_ID: &str = "dev.sabercoy.Entwine";
/// Used for file and folder names, e.g. `~/.local/share/entwine/entwine.json`.
const APP_NAME: &str = "entwine";
/// Used where people see the name: the window title, `~/Entwine/`.
const DISPLAY_NAME: &str = "Entwine";

fn main() -> glib::ExitCode {
    // `entwine <command>`: see `cli`.
    let args = match cli::prepare() {
        Ok(args) => args,
        Err(status) => return status,
    };
    // Every command line (even an empty one) goes to the one process
    // Entwine runs in, which carries it out or opens the window.
    let flags = gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    let shared = Shared::default();
    // A command needs no window, and so no GTK: which won't start without
    // a display (over SSH, say, or for the timer's run before the desktop
    // has started). Then it's carried out without GTK. (If the window is
    // open, it's still carried out there.)
    let app: gio::Application = if cli::has_command(&args) && gtk::init().is_err() {
        gio::Application::builder().application_id(APP_ID).flags(flags).build()
    } else {
        let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
        app.connect_startup(|_| load_css());
        app.connect_activate(glib::clone!(#[strong] shared, move |app| build_ui(app, &shared)));
        app.upcast()
    };
    app.connect_command_line(glib::clone!(#[strong] shared, move |app, cmdline| cli::run(app, cmdline, &shared)));
    let status = app.run_with_args(&args);
    shared.exit.get().unwrap_or(status)
}

/// What the process Entwine runs in keeps, whether or not its window is
/// open: the commands it carries out and the window share it.
#[derive(Clone, Default)]
pub struct Shared {
    store: Rc<OnceCell<ops::Store>>,
    /// The window's, while it's open.
    pub ctx: Rc<RefCell<Option<Ctx>>>,
    /// The exit status of a command typed into this process that took a
    /// while (see `cli`): it's known only once it's done, after the
    /// command line handler has returned.
    pub exit: Rc<Cell<Option<glib::ExitCode>>>,
}

impl Shared {
    /// Loaded when first needed, so a process that only hands a command
    /// on never reads it.
    pub fn store(&self) -> ops::Store {
        self.store.get_or_init(|| ops::Store { state: Rc::new(RefCell::new(State::load())), ..Default::default() }).clone()
    }
}

/// The few styles the theme doesn't have.
/// Colours are libadwaita's named ones (`@window_bg_color`), not its CSS
/// variables (`var(--window-bg-color)`): those need libadwaita 1.6.
fn load_css() {
    let mut css = String::from(
        // An opaque disc behind a button that sits on top of a picture, a
        // little bigger than the button, so the picture doesn't show
        // through it and there's a gap around it (as in GNOME Settings).
        ".cutout-button { background-color: @window_bg_color; border-radius: 9999px; padding: 2px; }
        /* The Library grid's tiles, as round as GNOME's app grid's. */
        flowbox.app-grid > flowboxchild { border-radius: 18px; }",
    );
    // `widgets::button_row`: libadwaita 1.6 and later style it as their
    // own button rows; before that, this does (as 1.6 does).
    if adw::major_version() == 1 && adw::minor_version() < 6 {
        css.push_str(
            "row.button > box { margin-left: 12px; margin-right: 12px; min-height: 40px; }
            row.button .title { font-weight: bold; }
            .boxed-list > row.button.suggested-action { background-color: @accent_bg_color; color: @accent_fg_color; border-bottom: none; }
            .boxed-list > row.button.suggested-action.activatable:hover { background-color: @accent_bg_color; background-image: image(alpha(currentColor, 0.1)); }
            .boxed-list > row.button.suggested-action.activatable:active { background-color: @accent_bg_color; background-image: image(rgba(0, 0, 6, 0.2)); }
            .boxed-list > row.button.suggested-action:disabled { opacity: 0.5; }
            .boxed-list > row.button.destructive-action { color: @destructive_color; }",
        );
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

/// What most of the UI needs to reach. Cloning it is cheap: every field is
/// a reference-counted handle, so clones all point at the same things.
#[derive(Clone)]
pub struct Ctx {
    // `Rc<RefCell<..>>` is the usual way to share mutable state between GTK
    // callbacks: `Rc` lets several closures own it, `RefCell` lets any of
    // them change it (checked at runtime instead of by the compiler).
    pub state: Rc<RefCell<State>>,
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    /// Pages stack up here: the main view, then an app's page on top.
    pub nav: adw::NavigationView,
    pub library: Library,
    /// Each app's update check or install (see `app_page::Updates`).
    pub updates: Rc<RefCell<app_page::Updates>>,
    /// How many installs are running (see `ops::Installing`).
    pub installing: Rc<Cell<usize>>,
    /// The apps launched from here that are still running, by name (once
    /// for each time). Not ones started some other way.
    pub running: Rc<RefCell<Vec<String>>>,
    /// Dropped programs waiting for their Add to Library form.
    pub waiting: Rc<RefCell<recent::Waiting>>,
    /// The Recent tab's list: one row per dropped file, newest first.
    pub recent: gtk::ListBox,
    /// Says when the system is out of sync with Auto update or Add to
    /// PATH, with a button that syncs it (see `check_sync`).
    pub sync_banner: adw::Banner,
}

impl Ctx {
    /// Show a brief message over the window.
    pub fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::new(text));
    }

    pub fn save(&self) {
        if let Err(e) = self.state.borrow().save() {
            self.toast(&format!("Couldn't save changes to {}: {e}", state::file_path().display()));
        }
    }

    /// The library, for `ops` that take a while.
    pub fn store(&self) -> ops::Store {
        ops::Store { state: self.state.clone(), installing: self.installing.clone(), running: self.running.clone() }
    }

    /// Change the state and save it.
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.borrow_mut());
        self.save();
    }

    /// Show what went wrong with a change made through `ops`, if anything
    /// (the window shows the change itself). Returns whether it was made.
    pub fn report(&self, result: Result<ops::Done, String>) -> bool {
        match result {
            Ok(done) => {
                for problem in &done.problems {
                    self.toast(problem);
                }
                true
            }
            Err(why) => {
                self.toast(&why);
                false
            }
        }
    }
}

fn build_ui(app: &adw::Application, shared: &Shared) {
    // Launching the app again while it's running shows the existing window.
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(DISPLAY_NAME)
        .default_width(960)
        .default_height(720)
        .build();
    // "Recent": one row per dropped file, newest first, with its progress.
    let recent_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .valign(gtk::Align::Start)
        .css_classes(["boxed-list"])
        .build();
    let ctx = Ctx {
        state: shared.store().state,
        window: window.clone(),
        toasts: adw::ToastOverlay::new(),
        nav: adw::NavigationView::new(),
        library: Library::new(),
        updates: Rc::default(),
        installing: shared.store().installing,
        running: shared.store().running,
        waiting: Rc::default(),
        recent: recent_list.clone(),
        sync_banner: adw::Banner::new(""),
    };
    ctx.library.connect(&ctx);
    // So commands carried out while it's open can show their changes.
    *shared.ctx.borrow_mut() = Some(ctx.clone());
    window.connect_close_request(glib::clone!(#[strong] shared, move |_| {
        shared.ctx.take();
        glib::Propagation::Proceed
    }));

    let recent_empty = adw::StatusPage::builder()
        .icon_name("folder-download-symbolic")
        .title("Nothing Added Yet")
        .description("Apps and versions you add appear here, with how adding them went")
        .build();
    let recent = gtk::Stack::new();
    recent.add_named(&recent_empty, Some("empty"));
    recent.add_named(&scrolled_list(&recent_list), Some("files"));

    // The two main views, switched between by tabs in the header bar.
    let views = adw::ViewStack::new();
    views.add_titled_with_icon(&ctx.library.widget, Some("library"), "Library", "view-grid-symbolic");
    views.add_titled_with_icon(&recent, Some("recent"), "Recent", "document-open-recent-symbolic");
    let switcher = adw::ViewSwitcher::builder().stack(&views).policy(adw::ViewSwitcherPolicy::Wide).build();

    let clear = gtk::Button::builder().label("Clear").visible(false).build();
    // The main menu. The Library puts "Icon size" above these in Grid view.
    ctx.library.menu_items.append(Some("Add from _Recipe…"), Some("app.add-recipe"));
    ctx.library.menu_items.append(Some("_Rescan Library Folder"), Some("app.rescan"));
    ctx.library.menu_items.append(Some("_Preferences"), Some("app.preferences"));
    let menu_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .popover(&ctx.library.menu)
        .primary(true) // F10 opens it
        .tooltip_text("Main Menu")
        .build();
    let main_view = adw::ToolbarView::new();
    // "+": add new apps with the file chooser, for anyone who'd rather not drag.
    let add = widgets::add_button("Add App…");
    add.set_action_name(Some("app.add-app"));
    let header = adw::HeaderBar::builder().title_widget(&switcher).build();
    header.pack_start(&add);
    header.pack_start(&clear);
    header.pack_end(&menu_button);

    main_view.add_top_bar(&header);
    main_view.add_top_bar(&ctx.sync_banner);
    ctx.sync_banner.connect_button_clicked(glib::clone!(#[strong] ctx, move |_| {
        let done = ops::sync_preferences(&ctx.state.borrow());
        if !done.message.is_empty() {
            ctx.toast(&done.message);
        }
        ctx.report(Ok(done));
        check_sync(&ctx);
    }));
    main_view.set_content(Some(&views));
    ctx.nav.add(&adw::NavigationPage::builder().title(DISPLAY_NAME).tag("main").child(&main_view).build());
    ctx.toasts.set_child(Some(&ctx.nav));
    window.set_content(Some(&ctx.toasts));

    // Show "Clear" and the list only on the Recent tab, and only when it has rows.
    let update_recent = Rc::new(glib::clone!(
        #[weak] views,
        #[weak] recent,
        #[weak] recent_list,
        #[weak] clear,
        move || {
            let has_rows = recent_list.first_child().is_some();
            recent.set_visible_child_name(if has_rows { "files" } else { "empty" });
            clear.set_visible(has_rows && views.visible_child_name().as_deref() == Some("recent"));
        }
    ));
    views.connect_visible_child_name_notify(glib::clone!(#[strong] update_recent, move |_| update_recent()));
    // Files dropped on an app's page get rows too, seen on coming back.
    ctx.nav.connect_visible_page_notify(glib::clone!(#[strong] update_recent, move |_| update_recent()));
    clear.connect_clicked(glib::clone!(
        #[weak] recent_list,
        #[strong] update_recent,
        move |_| {
            recent_list.remove_all();
            update_recent();
        }
    ));

    // Ctrl+O: the "+" of whichever page is showing (new apps on the main
    // view, new versions on an app's page).
    let add_here = gio::SimpleAction::new("add-here", None);
    add_here.connect_activate(glib::clone!(#[strong] ctx, move |_, _| {
        let page = ctx.nav.visible_page();
        if let Some(button) = page.and_then(|page| widgets::add_button_in(page.upcast_ref())) {
            button.emit_clicked();
        }
    }));
    app.add_action(&add_here);
    app.set_accels_for_action("app.add-here", &["<Control>o"]);

    // Main menu → Preferences, also on Ctrl+, (the GNOME convention).
    let preferences = gio::SimpleAction::new("preferences", None);
    preferences.connect_activate(glib::clone!(#[strong] ctx, move |_, _| preferences::show(&ctx)));
    app.add_action(&preferences);
    app.set_accels_for_action("app.preferences", &["<Control>comma"]);

    // Main menu → Rescan Library Folder, for changes made outside Entwine.
    let rescan = gio::SimpleAction::new("rescan", None);
    rescan.connect_activate(glib::clone!(#[strong] ctx, move |_, _| {
        library::check_library(&ctx);
        ctx.toast("Library folder checked");
    }));
    app.add_action(&rescan);

    // Files added on the main view (the Library, or Recent) are new apps.
    // They're shown on the Recent tab, where their progress appears.
    let add_apps = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] views,
        #[strong] update_recent,
        move |files: Vec<gio::File>| {
            views.set_visible_child_name("recent");
            for file in files {
                recent::add_file(&ctx, &file, Target::NewApp, None);
            }
            update_recent();
        }
    ));

    // "+", the empty Library's "Add App…", and Ctrl+O there.
    let add_app = gio::SimpleAction::new("add-app", None);
    add_app.connect_activate(glib::clone!(
        #[strong] ctx,
        #[strong] add_apps,
        move |_, _| {
            glib::spawn_future_local(glib::clone!(
                #[strong] ctx,
                #[strong] add_apps,
                async move {
                    let files = recent::choose_files(&ctx, "Add App").await;
                    if !files.is_empty() {
                        add_apps(files);
                    }
                }
            ));
        }
    ));
    app.add_action(&add_app);

    // Apps added from a recipe, which shows how its download goes in Recent.
    let add_recipe = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] views,
        #[strong] update_recent,
        move |recipe: recipe::Recipe| {
            views.set_visible_child_name("recent");
            recent::add_recipe(&ctx, recipe);
            update_recent();
        }
    ));

    // Main menu → Add from Recipe…: paste one, or open a recipe file.
    let ask_recipe = gio::SimpleAction::new("add-recipe", None);
    ask_recipe.connect_activate(glib::clone!(
        #[strong] ctx,
        #[strong] add_recipe,
        move |_, _| {
            let add_recipe = add_recipe.clone();
            recent::ask_for_recipe(&ctx, move |recipe| add_recipe(recipe));
        }
    ));
    app.add_action(&ask_recipe);

    // Ctrl+V on the Library: a recipe on the clipboard, or files copied (in
    // Files, say), are added. Only once nothing else has used it: a text
    // field that has the focus pastes into itself, as ever.
    let paste = gtk::ShortcutController::new();
    paste.set_propagation_phase(gtk::PropagationPhase::Bubble);
    paste.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("<Control>v"),
        Some(gtk::CallbackAction::new(glib::clone!(
            #[strong] ctx,
            #[strong] add_apps,
            #[strong] add_recipe,
            move |_, _| {
                let on_library = ctx.nav.visible_page().and_then(|page| page.tag()).as_deref() == Some("main");
                if !on_library || ctx.window.visible_dialog().is_some() {
                    return glib::Propagation::Proceed;
                }
                glib::spawn_future_local(glib::clone!(
                    #[strong] ctx,
                    #[strong] add_apps,
                    #[strong] add_recipe,
                    async move {
                        let clipboard = ctx.window.clipboard();
                        if clipboard.formats().contains_type(gdk::FileList::static_type()) {
                            if let Ok(value) = clipboard.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await
                                && let Ok(files) = value.get::<gdk::FileList>()
                            {
                                add_apps(files.files());
                            }
                            return;
                        }
                        match clipboard.read_text_future().await {
                            Ok(Some(text)) => match recipe::Recipe::parse(&text) {
                                Ok(recipe) => add_recipe(recipe),
                                Err(problem) => ctx.toast(&format!("Nothing to add from the clipboard: {problem}")),
                            },
                            _ => ctx.toast("Nothing to add from the clipboard: copy a recipe, or files"),
                        }
                    }
                ));
                glib::Propagation::Stop
            }
        ))),
    ));
    window.add_controller(paste);

    // Or dropped onto the main view. (An app's page takes drops of its own,
    // as new versions of it: see `app_page`.) GTK highlights the drop area
    // while a drag hovers over it.
    let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gdk::FileList>() else { return false };
        add_apps(files.files());
        true
    });
    main_view.add_controller(drop_target);

    window.present();
    // Unless a command is downloading one right now.
    if ctx.installing.get() == 0 {
        releases::clear_downloads();
    }
    // Bring the library in step with its folder (this also fills the list).
    library::check_library(&ctx);
    // Whether the system is in sync with Auto update and Add to PATH:
    // only looked at, not changed (see `check_sync`).
    check_sync(&ctx);
}

/// Show the banner if the system is out of sync with Auto update (its
/// timer) or Add to PATH (its link), and `ops::sync_preferences` can put
/// it right: on asking, with the banner's button, never by itself.
/// Preferences say what exactly is out of sync.
pub fn check_sync(ctx: &Ctx) {
    use ops::AutoUpdateSync;
    let out = ops::out_of_sync(&ctx.state.borrow());
    let (title, button) = match (out.auto_update, out.command_line) {
        (None, false) => {
            ctx.sync_banner.set_revealed(false);
            return;
        }
        (Some(AutoUpdateSync::Enable), false) => ("Updating apps in the background can be enabled", "Enable"),
        (Some(AutoUpdateSync::Sync), false) => ("Auto update preferences are out of sync", "Sync"),
        (None, true) => ("Command line preferences are out of sync", "Sync"),
        (Some(_), true) => ("Auto update and command line preferences are out of sync", "Sync"),
    };
    ctx.sync_banner.set_title(title);
    ctx.sync_banner.set_button_label(Some(button));
    ctx.sync_banner.set_revealed(true);
}
