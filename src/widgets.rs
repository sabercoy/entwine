//! Small widget helpers shared by several views.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::Ctx;
use crate::inspect::Inspection;
use crate::state::VersionLimit;

/// The widest a roomy dialog grows (see `present_roomy`): a form wider than
/// this is harder to read, not easier.
const ROOMY_MAX_WIDTH: i32 = 760;

/// Present a dialog that holds a form or a list (the Add to Library form,
/// say), sized from the main window rather than fixed: most of its height,
/// and wider with it, from `width` up to `ROOMY_MAX_WIDTH`. So maximizing
/// Entwine gives it room. (Libadwaita's dialogs can't be resized by hand;
/// short ones, asking or telling something, stay their own size.)
pub fn present_roomy(dialog: &impl IsA<adw::Dialog>, ctx: &Ctx, width: i32) {
    let (window_width, window_height) = (ctx.window.width(), ctx.window.height());
    dialog.set_content_width((window_width * 3 / 5).clamp(width, ROOMY_MAX_WIDTH.max(width)));
    dialog.set_content_height(window_height * 9 / 10);
    dialog.present(Some(&ctx.window));
}

/// Explain a group behind a button beside its title, rather than in text
/// always shown below it: pressing it opens a popover with `text` (by
/// keyboard or touch too, which a tooltip wouldn't be).
pub fn explain(group: &adw::PreferencesGroup, text: &str) {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        .max_width_chars(44)
        .xalign(0.0)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    let button = gtk::MenuButton::builder()
        .icon_name("help-about-symbolic")
        .tooltip_text("About This Section")
        .popover(&gtk::Popover::builder().child(&label).build())
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    group.set_header_suffix(Some(&button));
}

/// A row that's a button: its title (after `icon`, if any) centered and in
/// bold. What `adw::ButtonRow` is, which needs libadwaita 1.6; this works
/// with 1.5 (Ubuntu 24.04's) too. It has ButtonRow's style class, so
/// libadwaita 1.6 and later style it the same; for 1.5, see `load_css`.
/// Add `suggested-action` or `destructive-action` as with a ButtonRow.
/// `on_activated` runs something when it's pressed.
pub fn button_row(title: &str, icon: Option<&str>) -> adw::PreferencesRow {
    let content = gtk::Box::builder().spacing(6).halign(gtk::Align::Center).build();
    if let Some(icon) = icon {
        content.append(&gtk::Image::builder().icon_name(icon).valign(gtk::Align::Center).css_classes(["icon", "start"]).build());
    }
    let label = gtk::Label::builder().label(title).ellipsize(gtk::pango::EllipsizeMode::End).css_classes(["title"]).build();
    content.append(&label);
    // A PreferencesRow, not just a ListBoxRow: libadwaita 1.5's groups only
    // put those in their list (others go below it, as plain widgets).
    let row = adw::PreferencesRow::builder()
        .title(title)
        .child(&content)
        .activatable(true)
        .accessible_role(gtk::AccessibleRole::Button)
        .build();
    // (Not the builder's `css_classes`: that would replace the row's own.)
    row.add_css_class("button");
    row.upcast_ref::<gtk::Widget>().update_relation(&[gtk::accessible::Relation::LabelledBy(&[label.upcast_ref()])]);
    row
}

/// Run `activated` when a row is pressed (clicked, or Enter): its list says
/// so, once the row is in one. (As `adw::ActionRow` does it.)
pub fn on_activated(row: &impl IsA<gtk::ListBoxRow>, activated: impl Fn() + 'static) {
    let activated: Rc<dyn Fn()> = Rc::new(activated);
    let connect = Rc::new(move |row: &gtk::ListBoxRow| {
        let Some(list) = row.parent().and_downcast::<gtk::ListBox>() else { return };
        list.connect_row_activated(glib::clone!(
            #[weak] row,
            #[strong] activated,
            move |_, which| {
                if which == &row {
                    activated();
                }
            }
        ));
    });
    let row = row.upcast_ref::<gtk::ListBoxRow>();
    connect(row);
    row.connect_parent_notify(move |row| connect(row));
}

/// The widget name of a page's "+" button, by which Ctrl+O finds it.
const ADD_BUTTON: &str = "add-button";

/// A page's header bar "+" button, for adding files (`tooltip`: what it
/// adds). Ctrl+O presses the one on the page that's showing (see
/// `add_button_in`).
pub fn add_button(tooltip: &str) -> gtk::Button {
    gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text(tooltip).name(ADD_BUTTON).build()
}

/// The "+" button somewhere inside `widget` (a page), if it has one.
///
/// Why look it up, rather than give each page a shortcut of its own: those
/// go by where the keyboard focus is, and after an app's page opens, the
/// focus can still be on the (hidden) main view underneath.
pub fn add_button_in(widget: &gtk::Widget) -> Option<gtk::Button> {
    if widget.widget_name() == ADD_BUTTON {
        return widget.downcast_ref::<gtk::Button>().cloned();
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(button) = add_button_in(&current) {
            return Some(button);
        }
        child = current.next_sibling();
    }
    None
}

/// A dropped file's own icon if it has one GTK can load, else the generic
/// one for its kind of file.
pub fn file_icon(info: &Inspection, size: i32) -> gtk::Image {
    let image = gtk::Image::builder().pixel_size(size).build();
    show_icon(&image, info.meta.icon.as_ref().map(|icon| icon.0.as_slice()), info.kind.icon_name());
    image
}

/// Show an icon image's bytes (PNG, SVG, ...) in `image`, or if there are
/// none, or GTK can't read them, the theme's icon named `fallback`.
pub fn show_icon(image: &gtk::Image, bytes: Option<&[u8]>, fallback: &str) {
    match bytes.and_then(|bytes| gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok()) {
        Some(texture) => {
            image.set_paintable(Some(&texture));
            image.add_css_class("icon-dropshadow");
        }
        None => {
            image.set_icon_name(Some(fallback));
            image.remove_css_class("icon-dropshadow");
        }
    }
}

/// What an app's icon is, to say on its Icon row (see `IconRow`).
pub enum IconSetting<'a> {
    /// Its own: `has_own`, else there's none, so a generic one.
    Own { has_own: bool },
    /// The icon theme's called `name`, which its files name.
    Theme { name: &'a str },
    /// An image chosen for every version, from `url` if it came from one.
    Image { url: Option<&'a str> },
    /// A file among each version's own; `missing` in this version, if it is.
    FromFiles { path: &'a str, missing: Option<&'a str> },
}

impl<'a> IconSetting<'a> {
    /// What's shown with neither an image nor a file chosen: the icon
    /// theme's (`themed`), unless it's to be its own (`own_icon`) and it
    /// has one (`has_own`).
    pub fn unchosen(own_icon: bool, has_own: bool, themed: Option<&'a str>) -> Self {
        match themed {
            Some(name) if !own_icon || !has_own => IconSetting::Theme { name },
            _ => IconSetting::Own { has_own },
        }
    }

    pub fn subtitle(&self) -> String {
        match self {
            IconSetting::Own { has_own: true } => "Its own".into(),
            IconSetting::Own { has_own: false } => "A generic icon".into(),
            IconSetting::Theme { name } => format!("The icon theme's “{name}”"),
            IconSetting::Image { url: Some(url) } => format!("A copy of the image from {url}: the same in every version"),
            IconSetting::Image { url: None } => "A copy of the image chosen: the same in every version".into(),
            IconSetting::FromFiles { path, missing: None } => format!("{path}, from its files: each version shows its own"),
            IconSetting::FromFiles { path, missing: Some(version) } => format!("{path}, from its files: version {version} hasn't got it"),
        }
    }
}

/// An app's Icon row: a thumbnail of its icon, what it is (see
/// `IconSetting`), and a menu to change it. The menu runs `icon.choose`
/// (an image, for every version: see `choose_icon_image`), `icon.files`
/// (one of its files: see `choose_image_file`), `icon.theme` (the icon
/// theme's) and `icon.own` (its own): the caller adds the `icon` action
/// group to `row`.
// `glib::Downgrade`: a weak version (`IconRowWeak`), for its own menu's
// handlers to refer to it without keeping it alive forever.
#[derive(Clone, glib::Downgrade)]
pub struct IconRow {
    pub row: adw::ActionRow,
    thumbnail: gtk::Image,
    menu: gtk::MenuButton,
}

impl IconRow {
    pub fn new() -> Self {
        let row = adw::ActionRow::builder().title("Icon").use_markup(false).build(); // paths may contain "&" or "<"
        let thumbnail = gtk::Image::builder().pixel_size(32).build();
        row.add_prefix(&thumbnail);
        let menu = gtk::MenuButton::builder()
            .icon_name("document-edit-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Change Icon")
            .css_classes(["flat"])
            .build();
        row.add_suffix(&menu);
        row.set_activatable_widget(Some(&menu));
        IconRow { row, thumbnail, menu }
    }

    /// Show the icon (`texture`, else the theme's `fallback`), say what it
    /// is, and offer what it can change to: one of its files (`files`: it
    /// has image files), the icon theme's (`themed`: there is one), or its
    /// own (`has_own`, or with no theme's either, a generic one): each if
    /// it isn't already.
    pub fn show(&self, texture: Option<&gdk::Texture>, fallback: &str, setting: &IconSetting, files: bool, themed: bool, has_own: bool) {
        match texture {
            Some(texture) => self.thumbnail.set_paintable(Some(texture)),
            None => self.thumbnail.set_icon_name(Some(fallback)),
        }
        self.row.set_subtitle(&setting.subtitle());
        if matches!(setting, IconSetting::FromFiles { missing: Some(_), .. }) {
            self.row.add_css_class("warning");
        } else {
            self.row.remove_css_class("warning");
        }
        let menu = gio::Menu::new();
        menu.append(Some("_Choose an Image for Every Version…"), Some("icon.choose"));
        if files {
            menu.append(Some("_Use a File From Each Version…"), Some("icon.files"));
        }
        if themed && !matches!(setting, IconSetting::Theme { .. }) {
            menu.append(Some("Use the Icon _Theme's"), Some("icon.theme"));
        }
        if (has_own || !themed) && !matches!(setting, IconSetting::Own { .. }) {
            menu.append(Some("Use Its _Own Icon"), Some("icon.own"));
        }
        self.menu.set_menu_model(Some(&menu));
    }
}

/// The most image files listed to choose from (see `choose_image_file`).
const MOST_IMAGES_LISTED: usize = 300;

/// Ask which of an app's image files is its icon (see `App::icon_path`):
/// `images` are each one's path within its version, and where it is now.
/// `on_chosen` hears the path of the one chosen.
pub fn choose_image_file(ctx: &Ctx, images: Vec<(String, std::path::PathBuf)>, on_chosen: impl Fn(String) + 'static) {
    let dialog = adw::Dialog::builder().title("Use a File From Each Version").build();
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).valign(gtk::Align::Start).build();
    let on_chosen = Rc::new(on_chosen);
    for (path, file) in images.into_iter().take(MOST_IMAGES_LISTED) {
        let row = adw::ActionRow::builder().title(&path).use_markup(false).activatable(true).build();
        let image = gtk::Image::from_file(&file);
        image.set_pixel_size(32);
        row.add_prefix(&image);
        row.connect_activated(glib::clone!(
            #[strong] on_chosen,
            #[weak] dialog,
            move |_| {
                on_chosen(path.clone());
                dialog.close();
            }
        ));
        list.append(&row);
    }
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(12).margin_top(12).margin_bottom(12).margin_start(12).margin_end(12).build();
    content.append(
        &gtk::Label::builder()
            .label("Each version shows its own file at this path: if an update changes it, its icon changes too.")
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build(),
    );
    content.append(&list);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&gtk::ScrolledWindow::builder().child(&content).hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).build()));
    dialog.set_child(Some(&view));
    present_roomy(&dialog, ctx, 480);
}

/// Ask for an image to use as an app's icon. Returns it ready to save with
/// `files::save_icon` (see `files::icon_image`). `None` if cancelled, or
/// (after saying why) if it can't be used.
pub async fn choose_icon_image(ctx: &Ctx) -> Option<Vec<u8>> {
    let images = gtk::FileFilter::new();
    images.set_name(Some("Images"));
    images.add_mime_type("image/*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&images);
    let chooser = gtk::FileDialog::builder().title("Choose an Image for Every Version").filters(&filters).default_filter(&images).build();
    // Cancelling the chooser counts as an error: nothing to do then.
    let file = chooser.open_future(Some(&ctx.window)).await.ok()?;
    let bytes = match file.load_bytes_future().await {
        Ok((bytes, _)) => bytes,
        Err(e) => {
            ctx.toast(&format!("Couldn't read the image: {}", e.message()));
            return None;
        }
    };
    let image = crate::files::icon_image(&bytes);
    if image.is_none() {
        ctx.toast("That file isn't an image that can be used as an icon");
    }
    image
}

/// A drop-down whose first choice is "Default (…)" (`None`), followed by
/// the given values. `on_change` returns whether to accept the choice.
pub fn override_row<T: Copy + PartialEq + 'static>(
    title: &str,
    default_label: &str,
    choices: Vec<(T, String)>,
    current: Option<T>,
    on_change: impl Fn(Option<T>) -> bool + 'static,
) -> adw::ComboRow {
    let mut labels = vec![format!("Default ({default_label})")];
    labels.extend(choices.iter().map(|(_, label)| label.clone()));
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    // Index 0 is "Default"; the choices start at 1.
    let selected = current.and_then(|c| choices.iter().position(|(v, _)| *v == c)).map_or(0, |i| i + 1);
    combo_row(title, &labels, selected, move |i| on_change(if i == 0 { None } else { Some(choices[i - 1].0) }))
}

/// A list inside a centred, width-limited, scrollable area: the usual
/// GNOME layout for a page that's a list of rows.
pub fn scrolled_list(list: &gtk::ListBox) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::builder()
        .maximum_size(720)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .child(list)
        .build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build()
}

/// A row with a drop-down list of choices. `on_change` gets the index of
/// the newly chosen one, and returns whether to accept it; if not, the
/// row goes back to the previous choice.
pub fn combo_row(title: &str, labels: &[&str], selected: usize, on_change: impl Fn(usize) -> bool + 'static) -> adw::ComboRow {
    let row = adw::ComboRow::builder().title(title).model(&gtk::StringList::new(labels)).build();
    row.set_selected(selected as u32);
    // `Cell`: a value that closures can change without `&mut`, for small
    // `Copy` values like this index.
    let current = Rc::new(Cell::new(selected as u32));
    // Connected after setting the initial choice, so that doesn't count as a change.
    row.connect_selected_notify(move |row| {
        let index = row.selected();
        if index == current.get() {
            return; // e.g. we just put it back after a refused change
        }
        if on_change(index as usize) {
            current.set(index);
        } else {
            row.set_selected(current.get());
        }
    });
    row
}

/// The Version limit controls, the same in Preferences and on an app's
/// page: a drop-down (`Default (…)`, if `default` is given, then "Custom"
/// and "None"), and the number, shown only for "Custom".
///
/// `current` is the limit now (`None`: the default). `start` is the number
/// to show until one is chosen. `apply` saves a choice (`None`: use the
/// default), or refuses it with the lowest number it would allow; the
/// controls then go back to what was allowed.
pub fn version_limit_rows(
    default: Option<VersionLimit>,
    current: Option<VersionLimit>,
    start: u32,
    apply: impl Fn(Option<VersionLimit>) -> Result<(), u32> + 'static,
) -> (adw::ComboRow, adw::SpinRow) {
    // Room above 100 in case a bigger number was typed into entwine.json.
    let keep = adw::SpinRow::with_range(1.0, start.max(100) as f64, 1.0);
    keep.set_title("Custom version limit");
    // The explanation goes here, not on the drop-down: a subtitle there
    // leaves its choice too little room (it was "Specific num…").
    keep.set_subtitle("Counting the active version. Past the limit, the oldest goes to the Trash.");
    keep.set_value(start.max(1) as f64);
    keep.set_visible(matches!(current, Some(VersionLimit::Keep(_))));

    let choices = limit_choices(default.is_some());
    let mut labels: Vec<String> = default.map(|d| format!("Default ({})", d.label())).into_iter().collect();
    labels.extend(["Custom".to_string(), "None".to_string()]);
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let selected = match current {
        None => None,
        Some(VersionLimit::Keep(_)) => Some(Choice::Custom),
        Some(VersionLimit::Unlimited) => Some(Choice::None),
    };
    let selected = choices.iter().position(|c| *c == selected).unwrap_or(0);

    let apply = Rc::new(apply);
    let limit = combo_row(
        "Version limit",
        &labels,
        selected,
        glib::clone!(
            #[strong] apply,
            #[strong] choices,
            #[weak] keep,
            #[upgrade_or] false,
            move |i| {
                let wanted = match choices[i] {
                    None => None,
                    Some(Choice::Custom) => Some(VersionLimit::Keep(keep.value() as u32)),
                    Some(Choice::None) => Some(VersionLimit::Unlimited),
                };
                // Refused: `combo_row` puts the drop-down back.
                let accepted = apply(wanted).is_ok();
                if accepted {
                    keep.set_visible(choices[i] == Some(Choice::Custom));
                }
                accepted
            }
        ),
    );
    keep.connect_value_notify(glib::clone!(
        #[weak] limit,
        move |keep| {
            if choices[limit.selected() as usize] == Some(Choice::Custom)
                && let Err(lowest) = apply(Some(VersionLimit::Keep(keep.value() as u32)))
            {
                // This calls back in here, with a number that's allowed.
                keep.set_value(lowest as f64);
            }
        }
    ));
    (limit, keep)
}

/// The limit the `version_limit_rows` made with a `default` show now
/// (`None`: "Default").
pub fn shown_version_limit(limit: &adw::ComboRow, keep: &adw::SpinRow) -> Option<VersionLimit> {
    match limit_choices(true).get(limit.selected() as usize).copied().flatten() {
        None => None,
        Some(Choice::Custom) => Some(VersionLimit::Keep(keep.value() as u32)),
        Some(Choice::None) => Some(VersionLimit::Unlimited),
    }
}

/// The Version limit drop-down's choices, in order: `None` stands for "Default".
fn limit_choices(with_default: bool) -> Vec<Option<Choice>> {
    let default = with_default.then_some(None);
    default.into_iter().chain([Some(Choice::Custom), Some(Choice::None)]).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Custom,
    None,
}

/// Show a field as wrong, or not.
pub fn mark(row: &adw::EntryRow, ok: bool) {
    if ok {
        row.remove_css_class("error");
    } else {
        row.add_css_class("error");
    }
}

/// What "Run in" is, under its row (the add form's, and an app's page's).
pub const RUN_IN: &str = "The folder it's started in";

/// More on "Run in", and what "Launch options" mean, under the group
/// they're in (the add form's Options, and an app's General).
pub const RUN_IN_AND_LAUNCH_OPTIONS: &str = "An app finds, and makes, files it's given without a full path in the folder \
     it's run in. “Launch options” are added after the program, or, with %command% where the program \
     goes, are the whole command, as in Steam (MANGOHUD=1 %command% --fullscreen). In them, \
     $ENTWINE_DATA_FOLDER and $ENTWINE_VERSION_FOLDER are the app's data folder and its version's folder.";

