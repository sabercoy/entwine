//! Entwine: a GTK 4 + libadwaita app that keeps a library of AppImages,
//! programs and scripts, added by dropping them onto its window.

mod add;
mod addition;
mod app_page;
mod appimage;
mod archive;
mod cli;
mod desktop_entry;
mod files;
mod icon_theme;
mod icon_url;
mod inspect;
mod launch;
mod moving;
mod on_path;
mod own_install;
mod library;
mod ops;
mod preferences;
mod recipe;
mod releases;
mod state;
mod schedule;
mod scan;
mod system;
mod update_log;
mod update_log_page;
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
    let cli::Prepared { args, command } = match cli::prepare() {
        Ok(prepared) => prepared,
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
    let app: gio::Application = if command && gtk::init().is_err() {
        gio::Application::builder().application_id(APP_ID).flags(flags).build()
    } else {
        let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
        app.connect_startup(|_| {
            load_css();
            find_own_icon();
        });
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
        self.store
            .get_or_init(|| {
                let state = State::load();
                // An update that came with a new icon: the installed
                // Entwine shows it, in the app launcher too.
                if ops::refresh_own_icon(&state) {
                    let _ = desktop_entry::sync(&state);
                }
                ops::Store { state: Rc::new(RefCell::new(state)), ..Default::default() }
            })
            .clone()
    }
}

/// The few styles the theme doesn't have.
/// Colours are libadwaita's named ones (`@window_bg_color`), not its CSS
/// variables (`var(--window-bg-color)`): those need libadwaita 1.6.
fn load_css() {
    let mut css = String::from(
        // The Library grid's tiles, as round as GNOME's app grid's.
        "flowbox.app-grid > flowboxchild { border-radius: 18px; }",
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

/// While the window is open, an app making (or removing) its own menu
/// entry is seen within a second or two: Entwine's own entry for it goes
/// (see `desktop_entry`), and an open app page shows what's there now.
fn watch_app_menu(ctx: &Ctx) {
    let folder = desktop_entry::applications_folder();
    let _ = std::fs::create_dir_all(&folder);
    let Ok(monitor) = gio::File::for_path(&folder).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) else { return };
    let statuses = |ctx: &Ctx| {
        let state = ctx.store.state.borrow();
        state.apps.iter().map(|app| desktop_entry::status(&state, app)).collect::<Vec<_>>()
    };
    let shown = Rc::new(RefCell::new(statuses(ctx)));
    let pending: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
    monitor.connect_changed(glib::clone!(#[strong] ctx, move |_, _, _, _| {
        // Once things settle: an app (or Entwine) writes several in a row.
        if let Some(id) = pending.take() {
            id.remove();
        }
        let id = glib::timeout_add_local_once(std::time::Duration::from_secs(1), glib::clone!(
            #[strong] ctx,
            #[strong] pending,
            #[strong] shown,
            move || {
                pending.set(None);
                let _ = desktop_entry::sync(&ctx.store.state.borrow());
                let now = statuses(&ctx);
                if *shown.borrow() != now {
                    shown.replace(now);
                    app_page::refresh_open(&ctx, None);
                }
            }
        ));
        pending.set(Some(id));
    }));
    // Kept watching as long as the window is open.
    ctx.window.connect_destroy(move |_| {
        monitor.cancel();
    });
}

/// The longest message a toast shows whole, in characters, in the
/// narrowest window (more is cut off: see `Ctx::toast`).
const TOAST_LENGTH: usize = 70;

/// What most of the UI needs to reach. Cloning it is cheap: every field is
/// a reference-counted handle, so clones all point at the same things.
#[derive(Clone)]
pub struct Ctx {
    /// The library, and what's being done to it (shared with commands
    /// carried out while the window is open: see `Shared`).
    pub store: ops::Store,
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    /// Pages stack up here: the main view, then an app's page on top.
    pub nav: adw::NavigationView,
    pub library: Library,
    /// Each app's update check or install (see `app_page::Updates`).
    pub updates: Rc<RefCell<app_page::Updates>>,
    /// Dropped programs waiting for their Add to Library form.
    pub waiting: Rc<RefCell<add::recent::Waiting>>,
    /// The Recent tab's list: one row per dropped file, newest first.
    pub recent: gtk::ListBox,
    /// The main view's tabs: "library" and "recent".
    pub views: adw::ViewStack,
    /// Says when the system is out of sync with Auto update or Add to
    /// PATH, with a button that syncs it (see `check_sync`).
    pub sync_banner: adw::Banner,
    /// Redraws the Update Log page, while it's open.
    pub update_log_view: Rc<RefCell<Option<update_log_page::Redraw>>>,
}

impl Ctx {
    /// Show a brief message over the window. A toast is one line, cut off
    /// if it's longer, so a message too long for that has a Details button
    /// that shows all of it.
    pub fn toast(&self, text: &str) {
        // (As plain text: a file name may have `&` or `<` in it.)
        let toast = adw::Toast::builder().title(text).use_markup(false).build();
        if text.chars().count() > TOAST_LENGTH {
            toast.set_button_label(Some("Details"));
            // Longer than the usual 5 seconds: time to read some, and decide.
            toast.set_timeout(10);
            toast.connect_button_clicked(glib::clone!(#[weak(rename_to = window)] self.window, #[to_owned] text, move |_| {
                let details = adw::AlertDialog::builder().body(text.as_str()).body_use_markup(false).build();
                details.add_response("close", "_Close");
                details.present(Some(&window));
            }));
        }
        self.toasts.add_toast(toast);
    }

    pub fn save(&self) {
        let problem = self.store.state.borrow().save_problem();
        if let Some(problem) = problem {
            self.toast(&problem);
        }
    }

    /// Change the state and save it.
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.store.state.borrow_mut());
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

/// The About dialog: what Entwine is, its version, and (for bug reports)
/// where it keeps things.
fn show_about(ctx: &Ctx) {
    let state = ctx.store.state.borrow();
    let program = system::this_program().map(|path| system::home_relative(&path)).unwrap_or_else(|why| why);
    let debug_info = [
        format!("Entwine {}", env!("CARGO_PKG_VERSION")),
        format!("Program: {program}"),
        format!("Library: {}", system::home_relative(&state::file_path())),
        format!("Library folder: {}", system::home_relative(&state.defaults.library_location)),
        format!("GTK {}.{}.{}", gtk::major_version(), gtk::minor_version(), gtk::micro_version()),
        format!("libadwaita {}.{}.{}", adw::major_version(), adw::minor_version(), adw::micro_version()),
    ]
    .join("\n");
    let about = adw::AboutDialog::builder()
        .application_name(DISPLAY_NAME)
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments("A library of AppImages, programs and scripts, kept up to date from where they're released: GitHub, Codeberg, update feeds, or zsync files.\n\nEverything it does can also be done from a terminal: entwine --help says how.")
        .debug_info(debug_info)
        .build();
    about.present(Some(&ctx.window));
}

/// Let GTK find Entwine's icon by its name (`APP_ID`), for the About
/// dialog and the window's own icon: it's built in (see `ops::ICON`), and
/// written to Entwine's cache folder for GTK to find there, so it's there
/// wherever Entwine is run from (installed in its library, too).
fn find_own_icon() {
    let Some(display) = gdk::Display::default() else { return };
    let folder = glib::user_cache_dir().join(APP_NAME).join("icon");
    let file = folder.join(format!("{APP_ID}.svg"));
    if std::fs::read(&file).ok().as_deref() != Some(ops::ICON) {
        let _ = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&file, ops::ICON));
    }
    gtk::IconTheme::for_display(&display).add_search_path(&folder);
    gtk::Window::set_default_icon_name(APP_ID);
}

fn build_ui(app: &adw::Application, shared: &Shared) {
    // Launching the app again while it's running shows the existing window.
    if let Some(window) = app.active_window() {
        window.present();
        return;
    }

    // As it was when it was last closed.
    let size = shared.store().state.borrow().window.unwrap_or(state::WindowSize { width: 960, height: 720, maximized: false });
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(DISPLAY_NAME)
        .default_width(size.width)
        .default_height(size.height)
        .maximized(size.maximized)
        .build();
    // "Recent": one row per dropped file, newest first, with its progress.
    let recent_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .valign(gtk::Align::Start)
        .css_classes(["boxed-list"])
        .build();
    let ctx = Ctx {
        store: shared.store(),
        window: window.clone(),
        toasts: adw::ToastOverlay::new(),
        nav: adw::NavigationView::new(),
        library: Library::new(),
        updates: Rc::default(),
        waiting: Rc::default(),
        recent: recent_list.clone(),
        views: adw::ViewStack::new(),
        sync_banner: adw::Banner::new(""),
        update_log_view: Rc::default(),
    };
    ctx.library.connect(&ctx);
    // So commands carried out while it's open can show their changes.
    *shared.ctx.borrow_mut() = Some(ctx.clone());
    window.connect_close_request(glib::clone!(#[strong] shared, move |window| {
        if let Some(ctx) = shared.ctx.take() {
            // (Its default size follows its size, except while maximized.)
            let (width, height) = window.default_size();
            let size = Some(state::WindowSize { width, height, maximized: window.is_maximized() });
            if ctx.store.state.borrow().window != size {
                ctx.update(|state| state.window = size);
            }
        }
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
    let views = ctx.views.clone();
    views.add_titled_with_icon(&ctx.library.widget, Some("library"), "Library", "view-grid-symbolic");
    views.add_titled_with_icon(&recent, Some("recent"), "Recent", "document-open-recent-symbolic");
    let switcher = adw::ViewSwitcher::builder().stack(&views).policy(adw::ViewSwitcherPolicy::Wide).build();

    let clear = gtk::Button::builder().label("Clear").visible(false).build();
    // The main menu. The Library puts "Icon size" above these in Grid view.
    ctx.library.menu_items.append(Some("Add from _Recipe…"), Some("app.add-recipe"));
    ctx.library.menu_items.append(Some("_Rescan Library Folder"), Some("app.rescan"));
    ctx.library.menu_items.append(Some("Update _Log"), Some("app.update-log"));
    ctx.library.menu_items.append(Some("_Preferences"), Some("app.preferences"));
    // (Only while Entwine isn't installed in its library: see `own_install`.)
    let install_item = gio::MenuItem::new(Some("_Install Entwine…"), Some(&format!("app.{}", own_install::ACTION)));
    install_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    ctx.library.menu_items.append_item(&install_item);
    ctx.library.menu_items.append(Some("_About Entwine"), Some("app.about"));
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
        let done = ops::sync_preferences(&ctx.store.state.borrow());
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

    let update_log = gio::SimpleAction::new("update-log", None);
    update_log.connect_activate(glib::clone!(#[strong] ctx, move |_, _| update_log_page::open(&ctx, None)));
    app.add_action(&update_log);

    let about = gio::SimpleAction::new("about", None);
    about.connect_activate(glib::clone!(#[strong] ctx, move |_, _| show_about(&ctx)));
    app.add_action(&about);

    // Main menu → Install Entwine…, while it isn't (see `own_install`).
    let install_self = gio::SimpleAction::new(own_install::ACTION, None);
    install_self.connect_activate(glib::clone!(#[strong] ctx, move |_, _| {
        let offer = ops::install_offer(&ctx.store.state.borrow());
        if let Some(offer) = offer {
            own_install::show(&ctx, offer, false);
        }
    }));
    app.add_action(&install_self);

    // Main menu → Rescan Library Folder, for changes made outside Entwine.
    let rescan = gio::SimpleAction::new("rescan", None);
    rescan.connect_activate(glib::clone!(#[strong] ctx, move |_, _| {
        library::check_library(&ctx);
        ctx.toast("Library folder checked");
    }));
    app.add_action(&rescan);

    // Files added on the main view (the Library, or Recent) are a new app,
    // or (all recipes) a new app each.
    // They're shown on the Recent tab, where their progress appears.
    let add_apps = Rc::new(glib::clone!(
        #[strong] ctx,
        #[weak] views,
        #[strong] update_recent,
        move |files: Vec<gio::File>| {
            views.set_visible_child_name("recent");
            add::recent::add_files(&ctx, &files, Target::NewApp, None);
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
                    let files = add::recent::choose_files(&ctx, "Add App").await;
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
            add::recent::add_recipe(&ctx, recipe);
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
            add::recent::ask_for_recipe(&ctx, move |recipe| add_recipe(recipe));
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
    if ctx.store.installing.get() == 0 {
        releases::clear_downloads();
    }
    // Bring the library in step with its folder (this also fills the list).
    library::check_library(&ctx);
    // And again on coming back to it: an app used meanwhile may have
    // updated itself.
    ctx.window.connect_is_active_notify(glib::clone!(#[strong] ctx, move |window| {
        if window.is_active() {
            library::check_changes(&ctx);
        }
    }));
    watch_app_menu(&ctx);
    // `entwine.json` that couldn't be loaded (see `State::load`).
    if let Some(problem) = ctx.store.state.borrow_mut().load_problem.take() {
        ctx.toast(&problem);
    }
    // Whether the system is in sync with Auto update and Add to PATH:
    // only looked at, not changed (see `check_sync`).
    check_sync(&ctx);
    // Offer to install Entwine in its library, if it isn't (once per version).
    own_install::refresh(&ctx);
    let offer = ops::should_offer(&ctx.store.state.borrow());
    if let Some(offer) = offer {
        own_install::show(&ctx, offer, true);
    }
}

/// Show the banner if the system is out of sync with Auto update (its
/// timer) or Add to PATH (its link), and `ops::sync_preferences` can put
/// it right: on asking, with the banner's button, never by itself.
/// Preferences say what exactly is out of sync.
pub fn check_sync(ctx: &Ctx) {
    use ops::AutoUpdateSync;
    let out = ops::out_of_sync(&ctx.store.state.borrow());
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
