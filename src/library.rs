//! The Library view: every executable in the library, as a list or a grid
//! of icons. Opening one shows its page (see `app_page`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};

use crate::app_page::open_app;
use crate::state::{
    DEFAULT_GRID_ICON_SIZE, Executable, ExecutableType, GRID_ICON_SIZES, ICON_PIXELS, LibraryLayout, MAX_GRID_ICON_SIZE, Outcome, State,
};
use crate::sync::{self, Unknown};
use crate::{Ctx, files, inspect};

/// The list of executables. Cheap to clone: it only holds handles.
#[derive(Clone)]
pub struct Library {
    /// A banner (shown when the library folder has files the library
    /// doesn't know) above the list, the grid or, while the library is
    /// empty, a placeholder.
    pub widget: gtk::Box,
    stack: gtk::Stack,
    list: gtk::ListBox,
    grid: gtk::FlowBox,
    /// The app shown by each grid tile, in order, for opening it.
    grid_apps: Rc<RefCell<Vec<String>>>,
    banner: adw::Banner,
    /// The files the banner is about.
    unknown: Rc<RefCell<Vec<Unknown>>>,
    /// The main menu. In Grid view it starts with "Icon size  [−] [+]",
    /// then `menu_items`; in List view, only `menu_items`.
    pub menu: gtk::PopoverMenu,
    /// The main menu's own items (Preferences, ...), added by `main`.
    pub menu_items: gio::Menu,
    /// The layout `menu` was last built for, so it's only rebuilt when that
    /// changes (not on every zoom step, which would rebuild it under the
    /// pointer while it's open).
    menu_layout: Rc<Cell<Option<LibraryLayout>>>,
    zoom_in: gio::SimpleAction,
    zoom_out: gio::SimpleAction,
    zoom_reset: gio::SimpleAction,
}

impl Library {
    pub fn new() -> Self {
        let add = gtk::Button::builder()
            .label("_Add App…")
            .use_underline(true)
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .action_name("app.add-app")
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("folder-download-symbolic")
            .title("No Apps Yet")
            .description("Add an AppImage, program or script, or drag one into this window")
            .child(&add)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .css_classes(["boxed-list"])
            .build();
        // Like GNOME's app grid: only as wide as the tiles need and
        // centered, rather than stretched with the gaps growing, with a
        // small gap between the tiles' highlights.
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(12)
            .row_spacing(32)
            .column_spacing(32)
            .css_classes(["app-grid"])
            .build();
        let grid_clamp = adw::Clamp::builder()
            .maximum_size(1200)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .child(&grid)
            .build();
        let stack = gtk::Stack::builder().vexpand(true).build();
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&crate::scrolled_list(&list), Some("list"));
        stack.add_named(
            &gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&grid_clamp).build(),
            Some("grid"),
        );

        let banner = adw::Banner::builder().button_label("Add to Library").build();
        let widget = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
        widget.append(&banner);
        widget.append(&stack);

        Library {
            widget,
            stack,
            list,
            grid,
            grid_apps: Rc::default(),
            banner,
            unknown: Rc::default(),
            menu: gtk::PopoverMenu::from_model(None::<&gio::MenuModel>),
            menu_items: gio::Menu::new(),
            menu_layout: Rc::default(),
            zoom_in: gio::SimpleAction::new("zoom-in", None),
            zoom_out: gio::SimpleAction::new("zoom-out", None),
            zoom_reset: gio::SimpleAction::new("zoom-reset", None),
        }
    }

    /// Hook up the parts that need the rest of the UI. Call once, after
    /// `Ctx` exists.
    pub fn connect(&self, ctx: &Ctx) {
        self.banner.connect_button_clicked(glib::clone!(#[strong] ctx, move |_| add_unknown(&ctx)));
        // A click, or Enter on the focused tile.
        self.grid.connect_child_activated(glib::clone!(#[strong] ctx, move |_, tile| {
            let name = ctx.library.grid_apps.borrow().get(tile.index() as usize).cloned();
            if let Some(name) = name {
                open_app(&ctx, &name);
            }
        }));

        let Some(app) = ctx.window.application() else { return };
        let zooms: [(&gio::SimpleAction, ZoomStep, &[&str]); 3] = [
            (&self.zoom_in, |size| zoom_step(size, true), &["<Control>plus", "<Control>equal", "<Control>KP_Add"]),
            (&self.zoom_out, |size| zoom_step(size, false), &["<Control>minus", "<Control>KP_Subtract"]),
            (&self.zoom_reset, |_| Some(DEFAULT_GRID_ICON_SIZE), &["<Control>0", "<Control>KP_0"]),
        ];
        for (action, step, accels) in zooms {
            action.connect_activate(glib::clone!(#[strong] ctx, move |_, _| {
                let size = step(ctx.state.borrow().grid_icon_size);
                if let Some(size) = size {
                    ctx.update(|s| s.grid_icon_size = size);
                    ctx.library.refresh(&ctx);
                }
            }));
            app.add_action(action);
            app.set_accels_for_action(&format!("app.{}", action.name()), accels);
        }
    }

    /// Rebuild the list or grid from the state. Call after anything
    /// changes, including the layout.
    pub fn refresh(&self, ctx: &Ctx) {
        self.list.remove_all();
        self.grid.remove_all();
        self.grid_apps.borrow_mut().clear();
        let state = ctx.state.borrow();
        let page = match state.library_layout {
            LibraryLayout::List => {
                self.fill_list(ctx, &state);
                "list"
            }
            LibraryLayout::Grid => {
                self.fill_grid(&state);
                "grid"
            }
        };
        self.stack.set_visible_child_name(if state.executables.is_empty() { "empty" } else { page });

        // Zoom is for the grid: the list's icons are a fixed size.
        let grid = state.library_layout == LibraryLayout::Grid;
        let size = state.grid_icon_size;
        if self.menu_layout.replace(Some(state.library_layout)) != Some(state.library_layout) {
            self.build_menu(grid);
        }
        self.zoom_in.set_enabled(grid && zoom_step(size, true).is_some());
        self.zoom_out.set_enabled(grid && zoom_step(size, false).is_some());
        self.zoom_reset.set_enabled(grid && size != DEFAULT_GRID_ICON_SIZE);
    }

    /// The main menu, with "Icon size  [−] [+]" at the top in Grid view,
    /// as in GNOME's Files. (List view leaves the whole section out, not
    /// just the row: an empty section would still get a separator.)
    fn build_menu(&self, grid: bool) {
        let menu = gio::Menu::new();
        if grid {
            // "custom": a place for a widget, rather than a menu item.
            let icon_size = gio::MenuItem::new(None, None);
            icon_size.set_attribute_value("custom", Some(&"icon-size".to_variant()));
            let section = gio::Menu::new();
            section.append_item(&icon_size);
            menu.append_section(None, &section);
        }
        menu.append_section(None, &self.menu_items);
        self.menu.set_menu_model(Some(&menu));
        if grid {
            // A new row each time: the old one went with the old menu.
            self.menu.add_child(&icon_size_row(), "icon-size");
        }
    }

    fn fill_list(&self, ctx: &Ctx, state: &State) {
        for exe in &state.executables {
            let row = adw::ActionRow::builder()
                .title(&exe.display_name)
                .subtitle(summary(exe))
                .use_markup(false)
                .activatable(true)
                .build();
            row.add_prefix(&app_icon(state, exe, 32));
            if exe.active_missing() {
                row.add_suffix(&missing_warning());
            }
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let name = exe.display_name.clone();
            row.connect_activated(glib::clone!(#[strong] ctx, move |_| open_app(&ctx, &name)));
            self.list.append(&row);
        }
    }

    /// One tile per app: its icon with its name below. The grid's own cells
    /// are the tiles, so the theme's hover, press and focus styles apply to
    /// the whole square once.
    fn fill_grid(&self, state: &State) {
        let icon_size = grid_icon_size(state);
        // Just enough room around the icon for the name (two lines) below
        // it, so the highlight fits closely around the tile's content.
        let tile_size = icon_size + 48;
        // Roughly how many characters fit across the tile, so bigger tiles
        // wrap names less.
        let name_chars = (tile_size - 16) / 8;
        // No more columns than there are apps. Otherwise a wide window gets
        // empty columns on the right, and the apps look left-aligned
        // instead of centered.
        let columns = state.executables.len().clamp(1, 12) as u32;
        self.grid.set_max_children_per_line(columns);
        self.grid.set_min_children_per_line(columns.min(2));
        for exe in &state.executables {
            // The warning sits on the icon's corner, like a badge.
            let icon = gtk::Overlay::builder().child(&app_icon(state, exe, icon_size)).halign(gtk::Align::Center).build();
            if exe.active_missing() {
                let warning = missing_warning();
                warning.set_halign(gtk::Align::End);
                warning.set_valign(gtk::Align::End);
                icon.add_overlay(&warning);
            }
            let name = gtk::Label::builder()
                .label(&exe.display_name)
                .justify(gtk::Justification::Center)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(name_chars)
                .build();
            let content = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();
            content.append(&icon);
            content.append(&name);

            // A fixed square, centered in its column rather than stretched across it.
            let tile = gtk::FlowBoxChild::builder()
                .child(&content)
                .width_request(tile_size)
                .height_request(tile_size)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Start)
                .tooltip_text(format!("{}\n{}", exe.display_name, summary(exe)))
                .build();
            self.grid.append(&tile);
            self.grid_apps.borrow_mut().push(exe.display_name.clone());
        }
    }
}

fn missing_warning() -> gtk::Image {
    let warning = gtk::Image::from_icon_name("dialog-warning-symbolic");
    warning.set_tooltip_text(Some("The active version's file isn't in the library folder"));
    warning.add_css_class("warning");
    warning
}

/// Compare the library folder with the library, repair what's safe, and
/// report the rest (see `sync`). Run at startup and from "Rescan Library
/// Folder".
pub fn check_library(ctx: &Ctx) {
    let root = ctx.state.borrow().overridable.install_location.clone();
    match sync::migrate_layout(&root) {
        Ok(0) => {}
        Ok(moved) => eprintln!("Moved {moved} version folders into their apps' versions folders"),
        Err(e) => ctx.toast(&format!("Couldn't move the library into its new layout: {e}")),
    }
    // Only while nothing is being installed: an install's `.part` file looks
    // just like one left over from a crash.
    if ctx.installing.get() == 0
        && let Err(e) = sync::clean_up(&root)
    {
        eprintln!("Couldn't clean up {}: {e}", root.display());
    }
    let disk = match sync::scan(&root) {
        Ok(disk) => disk,
        Err(e) => {
            ctx.toast(&format!("Couldn't read the library folder: {e}"));
            return;
        }
    };
    let report = sync::reconcile(&mut ctx.state.borrow_mut(), &disk);

    if !report.renamed.is_empty() {
        ctx.save();
    }
    for (old, new) in &report.renamed {
        ctx.toast(&format!("“{old}” was renamed to “{new}” in the library folder; the library follows it"));
    }
    match &report.missing[..] {
        [] => {}
        [one] => ctx.toast(&format!("{one} is missing: its file isn't in the library folder")),
        many => ctx.toast(&format!("{} versions are missing: their files aren't in the library folder", many.len())),
    }

    let banner = &ctx.library.banner;
    banner.set_title(&match report.unknown.len() {
        1 => "1 file in the library folder isn't in the library".to_string(),
        n => format!("{n} files in the library folder aren't in the library"),
    });
    banner.set_revealed(!report.unknown.is_empty());
    *ctx.library.unknown.borrow_mut() = report.unknown;
    ctx.library.refresh(ctx);
}

/// Add the files the banner is about to the library, where they are.
fn add_unknown(ctx: &Ctx) {
    let unknown = ctx.library.unknown.take();
    let (mut added, mut skipped) = (0, 0);
    for found in &unknown {
        let Some(folder) = ctx.state.borrow().version_folder(&found.app, &found.version) else {
            skipped += 1;
            continue;
        };
        let path = folder.join(&found.file);
        let executable = std::fs::metadata(&path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        let Ok(info) = inspect::inspect(&path) else {
            skipped += 1;
            continue;
        };
        let outcome = ctx.state.borrow_mut().adopt(&info, &found.app, &found.version, executable);
        match outcome {
            Some(Outcome::NewExecutable | Outcome::Active | Outcome::NotActive { .. }) => {
                added += 1;
                if let Some(icon) = &info.meta.icon
                    && files::find_version_icon(&folder).is_none()
                {
                    let _ = files::save_version_icon(&folder, &icon.0);
                }
            }
            _ => skipped += 1,
        }
    }
    ctx.save();
    check_library(ctx);
    let mut message = format!("Added {added} to the library");
    if skipped > 0 {
        message += &format!("; {skipped} weren't programs and were left as they are");
    }
    ctx.toast(&message);
}

/// "0.16.0 · 3 versions · AppImage", or "0.15.2 (pinned) · ..."
pub(crate) fn summary(exe: &Executable) -> String {
    let count = match exe.versions.len() {
        1 => "1 version".to_string(),
        n => format!("{n} versions"),
    };
    let active = exe.active().map_or("No version", |v| v.version_name.as_str());
    let pinned = if exe.pinned_version.is_some() { " (pinned)" } else { "" };
    let missing = if exe.active_missing() { " (missing)" } else { "" };
    format!("{active}{pinned}{missing} · {count} · {}", exe.kind.label())
}

/// The icon size zoomed to, in pixels: for the grid, and an app's page.
/// Kept within sizes that still make a sensible grid, in case
/// entwine.json was edited by hand.
pub(crate) fn grid_icon_size(state: &State) -> i32 {
    state.grid_icon_size.clamp(GRID_ICON_SIZES[0], MAX_GRID_ICON_SIZE) as i32
}

/// The icon the user chose (saved in the app's folder), else the one saved
/// with the active version, else with the newest version that has one,
/// else a generic icon for the app's type.
pub(crate) fn app_icon(state: &State, exe: &Executable, size: i32) -> gtk::Image {
    let active_first = exe.active().into_iter().chain(exe.versions.iter().rev()).map(|v| &v.version_name);
    let version_icons = active_first
        .filter_map(|version| state.version_folder(&exe.display_name, version))
        .filter_map(|folder| files::find_version_icon(&folder));
    let texture = state
        .app_folder(&exe.display_name)
        .and_then(|folder| files::find_icon(&folder))
        .into_iter()
        .chain(version_icons)
        .find_map(|path| load_icon(&path));
    let image = match texture {
        Some(texture) => gtk::Image::from_paintable(Some(&texture)),
        None => gtk::Image::from_icon_name(match exe.kind {
            ExecutableType::Script => "text-x-script",
            _ => "application-x-executable",
        }),
    };
    image.set_pixel_size(size);
    image
}

thread_local! {
    /// Decoded icons by file, with the file's modification time when it was
    /// decoded, so redrawing the library (on every zoom step, say) doesn't
    /// decode them again, but a changed file is. (`thread_local`: GTK only
    /// ever runs on the main thread.)
    static ICONS: RefCell<HashMap<PathBuf, (Option<SystemTime>, gdk::Texture)>> = RefCell::default();
}

/// An icon file, decoded (or from `ICONS`), and shrunk to `ICON_PIXELS` if
/// it's bigger (see there for why). Icons Entwine saved are already that
/// small; this is for ones put in the library folder by hand. SVGs are drawn
/// at that size, so they stay sharp zoomed in.
fn load_icon(path: &Path) -> Option<gdk::Texture> {
    let max = ICON_PIXELS as i32;
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let cached = ICONS.with_borrow(|icons| icons.get(path).filter(|(when, _)| *when == modified).map(|(_, t)| t.clone()));
    if cached.is_some() {
        return cached;
    }
    let svg = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    let too_big = gdk_pixbuf::Pixbuf::file_info(path).is_some_and(|(_, w, h)| w.max(h) > max);
    let pixbuf = if svg || too_big {
        gdk_pixbuf::Pixbuf::from_file_at_scale(path, max, max, true)
    } else {
        gdk_pixbuf::Pixbuf::from_file(path)
    };
    let texture = gdk::Texture::for_pixbuf(&pixbuf.ok()?);
    ICONS.with_borrow_mut(|icons| icons.insert(path.to_path_buf(), (modified, texture.clone())));
    Some(texture)
}

/// "Icon size  [−] [+]": the buttons run the same actions as Ctrl+minus
/// and Ctrl+plus (and grey out at the smallest and biggest sizes). Like
/// GNOME's Files, there's no button to reset: Ctrl+0 does that.
fn icon_size_row() -> gtk::Box {
    let button = |icon: &str, action: &str, tooltip: &str| {
        gtk::Button::builder()
            .icon_name(icon)
            .action_name(action)
            .tooltip_text(tooltip)
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build()
    };
    // No space between the buttons: flat buttons are wider than their
    // icons, so the icons still end up about an icon's width apart, as in
    // Files.
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    buttons.append(&button("zoom-out-symbolic", "app.zoom-out", "Smaller Icons"));
    buttons.append(&button("zoom-in-symbolic", "app.zoom-in", "Larger Icons"));
    let row = gtk::Box::builder().spacing(6).margin_start(12).margin_end(6).build();
    row.append(&gtk::Label::builder().label("Icon size").hexpand(true).xalign(0.0).build());
    row.append(&buttons);
    row
}

/// The icon size a zoom action goes to from `size`, if it can go anywhere.
type ZoomStep = fn(u32) -> Option<u32>;

/// The next zoom step bigger (or smaller) than `size`, if there is one.
fn zoom_step(size: u32, bigger: bool) -> Option<u32> {
    if bigger {
        GRID_ICON_SIZES.iter().copied().find(|&step| step > size)
    } else {
        GRID_ICON_SIZES.iter().rev().copied().find(|&step| step < size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps() {
        assert_eq!(zoom_step(64, true), Some(96));
        assert_eq!(zoom_step(64, false), Some(48));
        assert_eq!(zoom_step(256, true), None);
        assert_eq!(zoom_step(32, false), None);
        // A size that isn't a step (typed into the file) goes to the
        // nearest step either way.
        assert_eq!(zoom_step(100, true), Some(128));
        assert_eq!(zoom_step(100, false), Some(96));
    }
}
