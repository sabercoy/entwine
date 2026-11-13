//! Entwine: a GTK 4 + libadwaita app that keeps a library of AppImages,
//! programs and scripts, added by dropping them onto its window.

mod add_form;
mod adding;
mod app_page;
mod appimage;
mod files;
mod inspect;
mod library;
mod preferences;
mod recent;
mod releases;
mod state;
mod sync;
mod version;
mod widgets;

use std::cell::{Cell, RefCell};
use std::path::Path;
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
    // Debug helper: `cargo run -- --inspect FILE...` prints what Entwine
    // detects in each file, without opening a window.
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, paths @ ..] = args.as_slice()
        && flag == "--inspect"
    {
        for path in paths {
            println!("{:#?}", inspect::inspect(Path::new(path)));
        }
        return glib::ExitCode::SUCCESS;
    }

    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|_| load_css());
    app.connect_activate(build_ui);
    app.run()
}

/// The few styles the theme doesn't have.
fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(
        // An opaque disc behind a button that sits on top of a picture, a
        // little bigger than the button, so the picture doesn't show
        // through it and there's a gap around it (as in GNOME Settings).
        ".cutout-button { background-color: var(--window-bg-color); border-radius: 9999px; padding: 2px; }
        /* The Library grid's tiles, as round as GNOME's app grid's. */
        flowbox.app-grid > flowboxchild { border-radius: 18px; }",
    );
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
    /// How many installs are running (see `recent::Installing`).
    pub installing: Rc<Cell<usize>>,
    /// Dropped programs waiting for their Add to Library form.
    pub waiting: Rc<RefCell<recent::Waiting>>,
    /// The Recent tab's list: one row per dropped file, newest first.
    pub recent: gtk::ListBox,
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

    /// Change the state and save it.
    pub fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.borrow_mut());
        self.save();
    }
}

fn build_ui(app: &adw::Application) {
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
        state: Rc::new(RefCell::new(State::load())),
        window: window.clone(),
        toasts: adw::ToastOverlay::new(),
        nav: adw::NavigationView::new(),
        library: Library::new(),
        updates: Rc::default(),
        installing: Rc::default(),
        waiting: Rc::default(),
        recent: recent_list.clone(),
    };
    ctx.library.connect(&ctx);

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
    // Bring the library in step with its folder (this also fills the list).
    library::check_library(&ctx);
}
