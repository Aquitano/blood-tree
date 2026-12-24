//! The window: top bar, lists on the left, treemap on the right, status line below.

mod lists;
mod map;
mod start;

use std::path::PathBuf;

use blood_tree_engine::saved;
use blood_tree_engine::scan::ROOT;
use rune::{Cursor, Cx, El, FileDialogOptions, FileDialogResult, Key, KeyEvent, Mods, Phase, PointerButton, PopupAnchor, PopupItem, PopupMenu, Spring, TextEdit, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit, Menu, TextInput};

use crate::format::{bytes, counted};
use crate::settings::{DIVIDER_RANGE, FastScan, Theme};
use crate::state::{BIN, CONFIRM_BUTTON, FAST_BUTTON, Job, NORMAL_BUTTON, State, Tab};
use crate::{icons, theme};

const TOP_BAR: f32 = 44.0;
const HEADER: f32 = 32.0;
const STATUS: f32 = 26.0;
const EDGE: f32 = 10.0;

const FILE_MANAGER: &str = if cfg!(windows) { "Explorer" } else if cfg!(target_os = "macos") { "Finder" } else { "file manager" };

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    // As in Explorer, a click on a button leaves the keyboard in the list.
    cx.keyboard_focus_only();
    let dark = s.settings.theme.is_dark(cx.system_dark());
    let k = theme::kit(dark);
    let mut layer = Vec::new();
    let body = match (&s.job, &s.report) {
        (Some(job), _) => scanning(job, s, &k),
        (None, Some(_)) => results(s, &k),
        (None, None) => start::view(s, &k),
    };
    confirm_dialog(s, &k, &mut layer);
    speed_dialog(s, &k, &mut layer);
    if let Some(request) = &s.popup {
        let menu = Menu::from_popup_menu("popup", request, |s: &mut State, picked, tx: &mut Tx| {
            s.popup = None;
            tx.resolve_popup_menu(picked);
        });
        menu.build(&k, &mut layer);
    }
    keys_dialog(s, &k, &mut layer);
    let root = col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .motion(Spring::NONE)
        .instant_changes()
        .preserve_focus_on_press(true)
        .on_button(|s: &mut State, button, _| {
            match button {
                PointerButton::Back => s.zoom_back(),
                PointerButton::Forward => s.zoom_forward(),
                _ => return false,
            }
            true
        })
        .on_layout(|s: &mut State, [_, _, w, _]| s.set_widths(w, s.settings.divider))
        .on_drop_files(|s: &mut State, paths, _| {
            if let Some(folder) = paths.iter().find(|p| p.is_dir()) {
                s.scan_picked(folder.clone());
            }
        })
        .child(body)
        // The map is painted for one theme. The new key mounts this again when the theme changes.
        .child(el().key(if dark { "dark" } else { "light" }).absolute(0.0, 0.0).size(0.0, 0.0).on_mount(move |s: &mut State, _| s.set_dark(dark)));
    rune_kit::root(root, layer)
}

pub(super) fn line(k: &Kit) -> El {
    // Rounds to one device pixel at 100 and 125 %, where a full point would alternate between one and two.
    el().w_full().h(0.8).pixel_snap(true).fill(theme::rule(k))
}

fn results(s: &State, k: &Kit) -> El {
    let list = match s.tab {
        Tab::Folders => lists::folders(s, k),
        Tab::Files => lists::files(s, k),
        Tab::Types => lists::types(s, k),
        Tab::Duplicates => lists::duplicates(s, k),
        Tab::CleanUp => lists::cleanup(s, k),
        Tab::Changes => lists::changes(s, k),
    };
    let left = col().key("lists").grow(s.settings.divider).min_w(320.0).h_full().on_key_preview(list_key).child(tabs(s, k)).child(line(k)).child(list);
    let right = col().key("map-side").grow(1.0 - s.settings.divider).min_w(240.0).h_full().child(map::header(s, k)).child(line(k)).child(map::map(s, k));
    let divider = el()
        .key("divider")
        .w(7.0)
        .h_full()
        .center()
        .cursor(Cursor::ResizeColumn)
        .child(el().w(1.0).h_full().fill(theme::rule(k)))
        .on_drag(|s: &mut State, drag, _| {
            if drag.phase == Phase::Down {
                drag.data = s.settings.divider;
            }
            // The map hears of the pointer during the drag, but not that it left.
            s.point_at(None);
            s.set_widths(s.width, (drag.data + drag.dx / s.width.max(1.0)).clamp(*DIVIDER_RANGE.start(), *DIVIDER_RANGE.end()));
        });
    col()
        .w_full()
        .h_full()
        .child(top_bar(s, k))
        .child(line(k))
        .child(row().w_full().grow(1.0).min_h(0.0).child(left).child(divider).child(right))
        .child(line(k))
        .child(status(s, k))
}

/// The table only reports a move, so End on the last row would leave several rows selected.
fn list_key(s: &mut State, event: &KeyEvent, _: &mut Tx) -> bool {
    let moves = matches!(event.key, Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown);
    if moves && event.mods == Mods::NONE {
        s.select_current_only();
    }
    false
}

fn top_bar(s: &State, k: &Kit) -> El {
    let Some(tree) = s.tree() else { return el() };
    let root = tree.name(ROOT);
    let used = tree.allocated(ROOT);
    let volume = s.volume();
    let mut place = row()
        .key("place")
        .role("button")
        .label("Choose another drive or folder")
        .focusable(true)
        .shrink()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .radius(k.radius.sm)
        .items_center()
        .hover(k.c.hover)
        .on_press(open_places)
        .child(icon(if volume.is_some() { &icons::DRIVE } else { &icons::FOLDER }, 16.0).color(k.c.icon_muted))
        .child(text(volume.map_or_else(|| root.to_owned(), start::name)).font(k.ty.ui_medium).color(k.c.text_base).max_w(280.0).truncate_middle());
    if let Some(v) = volume {
        let filled = (v.total - v.free) as f32 / v.total.max(1) as f32;
        place = place
            .child(start::meter(filled, 72.0, 4.0, k))
            .child(text(format!("{} free of {}", bytes(v.free), bytes(v.total))).font(theme::numbers(k.ty.small)).color(k.c.text_muted));
    } else {
        place = place.child(text(bytes(used)).font(theme::numbers(k.ty.small)).color(k.c.text_muted));
    }
    place = place.child(icon(&icons::DOWN, 12.0).color(k.c.icon_muted));

    let mut search = TextInput::new(&s.search)
        .label("Search files")
        .placeholder("Find files, e.g. *.mp4 >1g older:1y")
        .leading_icon(&icons::SEARCH)
        .width(Some(300.0))
        .on_edit(|s: &mut State| &mut s.search)
        .on_key_preview(search_key)
        .on_change(|s: &mut State, _| {
            s.search_changed();
            if s.tab != Tab::Files {
                s.open_tab(Tab::Files);
            }
        });
    if !s.search.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut State, tx| {
            s.search = TextEdit::default();
            s.search_changed();
            tx.focus("search", true);
        });
    }

    row()
        .key("top-bar")
        .w_full()
        .h(TOP_BAR)
        .pl(EDGE - 8.0)
        .pr(EDGE)
        .gap(4.0)
        .items_center()
        .fill(theme::chrome(k))
        .child(place)
        .child(
            Button::new("Rescan")
                .variant(ButtonVariant::Ghost)
                .help("Scan again (F5)")
                .leading(icon(&icons::REFRESH, 14.0).color(k.c.icon_muted))
                .on_press(|s: &mut State| s.rescan())
                .build(k)
                .key("rescan"),
        )
        .child(more_button(k))
        .child(spacer())
        .child(search.build(k).key("search"))
}

/// Leaves the search field for the list. The field would keep these keys to itself.
fn search_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape if !s.search.text.is_empty() => s.search_for(String::new()),
        Key::Escape => s.focus_list(),
        Key::Enter | Key::Down => {
            s.focus_list();
            s.move_to_first_row(tx);
        }
        _ => return false,
    }
    true
}

pub(super) fn more_button(k: &Kit) -> El {
    row()
        .key("more")
        .role("button")
        .label("More")
        .focusable(true)
        .size(30.0, 30.0)
        .center()
        .radius(k.radius.sm)
        .hover(k.c.hover)
        .on_press(open_more)
        .child(icon(&icons::MORE, 16.0).color(k.c.icon_muted))
}

/// What is needed less often: files with scans, the settings and help.
fn open_more(s: &mut State, tx: &mut Tx) {
    let choices = |options: [(&'static str, &'static str, bool); 3]| {
        PopupMenu::new().items(options.map(|(id, title, is_on)| PopupItem::new(id, title).checked(is_on)))
    };
    let mut menu = PopupMenu::new();
    if s.report.is_some() {
        menu = menu
            .item(PopupItem::new("compare", "Compare with an earlier scan..."))
            .item(PopupItem::new("save", "Save this scan..."))
            .item(PopupItem::new("open", "Open a saved scan or WizTree CSV..."))
            .item(PopupItem::new("csv", "Export as CSV..."))
            .separator();
    }
    let theme = s.settings.theme;
    menu = menu.submenu(
        "Theme",
        choices([("system", "Same as system", theme == Theme::System), ("light", "Light", theme == Theme::Light), ("dark", "Dark", theme == Theme::Dark)]),
    );
    if cfg!(windows) {
        let fast = s.settings.fast_scan;
        menu = menu.submenu(
            "Scan drives as administrator",
            choices([("ask", "Ask each time", fast == FastScan::Ask), ("always", "Always", fast == FastScan::Always), ("never", "Never", fast == FastScan::Never)]),
        );
    }
    if s.can_elevate() {
        menu = menu.item(PopupItem::new("elevate", "Restart as administrator..."));
    }
    let mut keys = PopupItem::new("keys", "Keys and mouse");
    if let Ok(shortcut) = "f1".parse() {
        keys = keys.key_equivalent(shortcut);
    }
    menu = menu.separator().item(keys);
    let set_theme = |s: &mut State, tx: &mut Tx, theme: Theme| {
        s.set_theme(theme);
        tx.set_color_scheme(theme.scheme());
    };
    let name = s.tree().map(saved::file_stem).unwrap_or_default();
    tx.popup_menu(menu, "more", move |s: &mut State, picked, tx| match picked {
        Some("compare") => pick_file(tx, State::compare_with),
        Some("open") => pick_file(tx, State::open_saved),
        Some("save") => save_as(tx, format!("{name}.btsnap"), State::save_snapshot),
        Some("csv") => save_as(tx, format!("{name}.csv"), State::export_csv),
        Some("system") => set_theme(s, tx, Theme::System),
        Some("light") => set_theme(s, tx, Theme::Light),
        Some("dark") => set_theme(s, tx, Theme::Dark),
        Some("ask") => s.set_fast_scan(FastScan::Ask),
        Some("always") => s.set_fast_scan(FastScan::Always),
        Some("never") => s.set_fast_scan(FastScan::Never),
        Some("elevate") => s.elevate(s.tree().map(|t| t.path(ROOT)), None),
        Some("keys") => s.shows_keys = true,
        _ => {}
    });
}

pub(super) fn pick_file(tx: &mut Tx, then: fn(&mut State, PathBuf)) {
    let options = FileDialogOptions::new().filter("Saved scans", &["btsnap", "csv"]);
    tx.open_file(options, move |s: &mut State, answer, _: &mut Tx| picked_path(s, answer, then));
}

fn save_as(tx: &mut Tx, file_name: String, then: fn(&mut State, PathBuf)) {
    let options = FileDialogOptions { file_name: Some(file_name), ..FileDialogOptions::default() };
    tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| picked_path(s, answer, then));
}

fn picked_path(s: &mut State, answer: FileDialogResult, then: fn(&mut State, PathBuf)) {
    match answer {
        Ok(Some(path)) => then(s, path),
        Ok(None) => {}
        Err(error) => s.error = Some(error.to_string()),
    }
}

/// Menu with every drive, a folder picker and the way back to the start page.
fn open_places(s: &mut State, tx: &mut Tx) {
    let mut menu = PopupMenu::new();
    for (i, volume) in s.volumes.iter().enumerate() {
        menu = menu.item(PopupItem::new(i.to_string(), format!("{}   {} free", start::name(volume), bytes(volume.free))));
    }
    menu = menu.separator().item(PopupItem::new("folder", "Choose folder...")).item(PopupItem::new("start", "All drives"));
    tx.popup_menu(menu, "place", |s: &mut State, picked, tx| match picked {
        Some("folder") => choose_folder(s, tx),
        Some("start") => s.close(),
        Some(index) => {
            let root = index.parse().ok().and_then(|i: usize| s.volumes.get(i)).map(|v| v.root.clone());
            if let Some(root) = root {
                s.scan_picked(root);
            }
        }
        None => {}
    });
}

pub(super) fn choose_folder(_: &mut State, tx: &mut Tx) {
    tx.open_folder(FileDialogOptions::default(), |s: &mut State, answer, _: &mut Tx| picked_path(s, answer, State::scan_picked));
}

fn tabs(s: &State, k: &Kit) -> El {
    let mut bar = row().key("tabs").role("tablist").w_full().h(HEADER).px(EDGE - 8.0).items_center();
    for tab in Tab::ALL {
        if tab == Tab::Changes && s.comparison.is_none() {
            continue;
        }
        let on = s.tab == tab;
        let badge = match tab {
            Tab::Files => s.matches.as_ref().map(|m| m.total),
            _ => None,
        };
        let mut label = row()
            .key(format!("tab-{}", tab.label()))
            .role("tab")
            .label(tab.label())
            .a11y_selected(on)
            .focusable(true)
            .h_full()
            .px(8.0)
            .gap(5.0)
            .items_center()
            .press_on_down()
            .on_press(move |s: &mut State| {
                s.open_tab(tab);
                s.focus_list();
            })
            .child(text(tab.label()).font(if on { k.ty.ui_medium } else { k.ty.ui }).color(if on { k.c.text_base } else { k.c.text_muted }));
        if let Some(n) = badge {
            label = label.child(text(crate::format::count(n as u64)).font(theme::numbers(k.ty.small)).color(k.c.text_muted));
        }
        if on {
            label = label.child(el().pin(Some(8.0), None, Some(8.0), Some(0.0)).h(2.0).fill(theme::accent(k.dark)));
        }
        bar = bar.child(label);
    }
    bar
}

fn status(s: &State, k: &Kit) -> El {
    let small = theme::numbers(k.ty.small);
    let muted = |t: String| text(t).font(small).color(k.c.text_muted);
    let mut bar = row().key("status").w_full().h(STATUS).px(EDGE).gap(14.0).items_center().fill(theme::chrome(k));
    let Some(report) = &s.report else { return bar };
    if let Some(error) = &s.error {
        return bar.child(text(error.clone()).grow(1.0).min_w(0.0).font(small).color(k.c.danger.fg).truncate()).child(
            Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.error = None).build(k).key("dismiss"),
        );
    }
    bar = bar.child(text(s.pointed.get().to_string()).key("pointed").grow(1.0).min_w(0.0).font(small).color(k.c.text_base).truncate_middle().live_text(&s.pointed));
    if let Some(notice) = &s.notice {
        bar = bar.child(muted(notice.clone()));
    }
    if s.selection().len() > 1 {
        let count = crate::format::count(s.selection().len() as u64);
        bar = bar.child(text(format!("{count} selected, {}", bytes(s.selected_bytes()))).key("selected").font(small).color(k.c.text_base));
    }
    if report.unreadable > 0 {
        bar = bar.child(muted(format!("{} without access", counted(report.unreadable as u64, "folder"))));
    }
    bar
}

fn scanning(job: &Job, s: &State, k: &Kit) -> El {
    let p = job.progress;
    let volume = s.volumes.iter().find(|v| v.root == job.root);
    let mut block = col().key("scanning").w(420.0).gap(6.0).child(
        text(format!("Scanning {}", volume.map_or_else(|| job.root.display().to_string(), start::name))).font(k.ty.body_medium).color(k.c.text_base).truncate_middle(),
    );
    if let Some(v) = volume {
        let used = (v.total - v.free).max(1);
        block = block.child(start::meter((p.allocated as f32 / used as f32).min(1.0), 420.0, 6.0, k));
    }
    block = block.child(
        text(format!("{} found in {} and {}", bytes(p.allocated), counted(p.files, "file"), counted(p.dirs, "folder")))
            .font(theme::numbers(k.ty.ui))
            .color(k.c.text_muted),
    );
    col()
        .w_full()
        .h_full()
        .center()
        .child(block.child(row().pt(8.0).child(Button::new("Cancel").on_press(State::cancel_scan).build(k).key("cancel"))))
}

/// The right-click menu, the same for rows and tiles. It acts on everything that is selected.
pub fn open_item_menu(s: &mut State, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    let Some(tree) = s.tree() else { return };
    let selection = s.selection();
    let count = selection.len();
    if count == 0 {
        return;
    }
    let several = |one: &str, many: &str| if count == 1 { one.to_owned() } else { many.replace('#', &crate::format::count(count as u64)) };
    let item = |id: &str, title: String, keys: &str| {
        let item = PopupItem::new(id, title);
        match keys.parse() {
            Ok(shortcut) => item.key_equivalent(shortcut),
            Err(_) => item,
        }
    };
    let mut menu = PopupMenu::new()
        .item(item("open", several("Open", "Open # items"), "enter"))
        .item(item("reveal", format!("Show in {FILE_MANAGER}"), "mod+e"));
    if let Some(id) = selection.only() {
        menu = menu.item(PopupItem::new("terminal", "Open terminal here")).separator();
        if tree.is_dir(id) {
            menu = menu.item(PopupItem::new("zoom", "Show only this folder in the map")).item(PopupItem::new("scan", "Scan only this folder"));
        } else if let Some((_, extension)) = tree.name(id).rsplit_once('.') {
            menu = menu.item(PopupItem::new("same", format!("Find all .{} files", extension.to_lowercase())));
        }
        if s.tab != Tab::Folders {
            menu = menu.item(PopupItem::new("locate", "Show in folder list"));
        }
    }
    menu = menu.separator().item(item("path", several("Copy path", "Copy # paths"), "mod+c"));
    if count == 1 && cfg!(not(target_os = "linux")) {
        menu = menu.item(item("properties", "Properties".to_owned(), "alt+enter"));
    }
    let can_remove = selection.topmost(tree).into_iter().any(|id| s.can_remove(id));
    let remove = several(&format!("Move to {BIN}..."), &format!("Move # items to {BIN}..."));
    menu = menu.separator().item(item("trash", remove, "delete").enabled(can_remove).destructive(true));
    tx.popup_menu(menu, at, |s: &mut State, picked, tx| match (picked, s.selection().only()) {
        (Some("open"), _) => s.open_selected(),
        (Some("reveal"), _) => s.reveal_selected(),
        (Some("path"), _) => s.copy_paths(tx),
        (Some("trash"), _) => s.ask_to_remove(),
        (Some("terminal"), _) => s.open_terminal(),
        (Some("properties"), _) => s.show_properties(),
        (Some("zoom"), Some(id)) => s.zoom_to(id),
        (Some("locate"), Some(id)) => s.reveal(id, tx),
        (Some("scan"), Some(id)) => {
            if let Some(path) = s.tree().map(|t| t.path(id)) {
                s.scan_picked(path);
            }
        }
        (Some("same"), Some(id)) => {
            let extension = s.tree().and_then(|t| t.name(id).rsplit_once('.').map(|(_, e)| e.to_lowercase()));
            s.search_for(format!("*.{}", extension.unwrap_or_default()));
        }
        _ => {}
    });
}

/// Opens the same menu from the keyboard, below the row it is on.
pub fn open_menu_at_cursor(s: &mut State, tx: &mut Tx) {
    if let Some(key) = s.cursor_key() {
        open_item_menu(s, format!("{}/{key}", s.tab.table()), tx);
    }
}

fn speed_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(choice) = &s.choosing else { return };
    let drive = choice.root.display().to_string();
    let drive = drive.trim_end_matches('\\');
    let line = |line: &'static str| text(line).font(k.ty.ui).color(k.c.text_muted).wrap();
    let (fast, normal) = if choice.is_declined { ("Try again", ButtonVariant::Contrast) } else { ("Fast scan as administrator", ButtonVariant::default()) };
    let body = col()
        .key("speed-body")
        .gap(10.0)
        .child(line(if choice.is_declined {
            "The fast scan did not start, because administrator rights were declined."
        } else {
            "The fast scan takes seconds, but Windows allows it only for administrators and will ask you first."
        }))
        .child(line("The normal scan opens every folder, which can take minutes and slow other programs down."))
        .child(
            Checkbox::new(choice.is_remembered)
                .label("Remember my choice")
                .on_toggle(|s: &mut State| s.choosing.iter_mut().for_each(|choice| choice.is_remembered = !choice.is_remembered))
                .build(k)
                .key("remember"),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .child(spacer())
                .child(Button::new("Normal scan").variant(normal).on_press(State::scan_normally).build(k).key(NORMAL_BUTTON))
                .child(
                    Button::new(fast)
                        .variant(if choice.is_declined { ButtonVariant::default() } else { ButtonVariant::Contrast })
                        .on_press(|s: &mut State| s.scan_fast())
                        .build(k)
                        .key(FAST_BUTTON),
                ),
        );
    Dialog::new("speed", format!("How should {drive} be scanned?"))
        .open(true)
        .width(460.0)
        .fit()
        .body_padded(true)
        .click_outside(true)
        .on_close(|s: &mut State| s.choosing = None)
        .child(body)
        .build(k, layer);
}

fn keys_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.shows_keys {
        return;
    }
    let ctrl = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
    let keys = [
        ("Enter, double-click".to_owned(), "Open the file or folder".to_owned()),
        ("Double-click in the map".to_owned(), "Show only that folder in the map".to_owned()),
        ("Backspace".to_owned(), "Go one folder up in the map".to_owned()),
        ("Alt+Left, Alt+Right".to_owned(), "Go back and forward in the map".to_owned()),
        (format!("{ctrl}+click, Shift+click"), "Select several".to_owned()),
        (format!("{ctrl}+A"), "Select everything in the folder".to_owned()),
        ("Left, Right".to_owned(), "Close and open a folder in the list".to_owned()),
        ("Letters".to_owned(), "Jump to a name".to_owned()),
        (format!("{ctrl}+F"), "Search all files".to_owned()),
        (format!("{ctrl}+1 to {ctrl}+5"), "Switch between the tabs".to_owned()),
        (format!("{ctrl}+C"), "Copy the paths".to_owned()),
        (format!("{ctrl}+E"), format!("Show in {FILE_MANAGER}")),
        ("Alt+Enter".to_owned(), "Show the properties".to_owned()),
        ("Delete".to_owned(), format!("Move to the {BIN}, after asking")),
        ("F5".to_owned(), "Scan again".to_owned()),
    ];
    let body = col().key("keys-body").gap(5.0).children(keys.map(|(key, action)| {
        row().w_full().child(text(key).w(170.0).font(k.ty.ui).color(k.c.text_base)).child(text(action).font(k.ty.ui).color(k.c.text_muted))
    }));
    Dialog::new("keys", "Keys and mouse")
        .open(true)
        .width(440.0)
        .fit()
        .body_padded(true)
        .click_outside(true)
        .on_close(|s: &mut State| s.shows_keys = false)
        .child(body)
        .build(k, layer);
}

fn confirm_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    const MOST_NAMED: usize = 5;
    let (Some(confirm), Some(tree)) = (&s.confirming, s.tree()) else { return };
    let ids = &confirm.ids;
    let total = bytes(ids.iter().map(|&id| tree.counted(id)).sum());
    let folders = ids.iter().filter(|&&id| tree.is_dir(id)).count();
    let files: u64 = ids.iter().map(|&id| u64::from(tree.files(id))).sum();
    let what = match (ids.as_slice(), folders) {
        ([_], 0) => "the file".to_owned(),
        ([_], _) => format!("the folder with {}", counted(files, "file")),
        (_, 0) => counted(files, "file"),
        _ => format!("{} with {}", counted(ids.len() as u64, "item"), counted(files, "file")),
    };
    let mut paths = col().gap(3.0);
    for &id in ids.iter().take(MOST_NAMED) {
        let path = text(tree.path(id).display().to_string()).font(k.ty.ui_medium).color(k.c.text_base);
        paths = paths.child(if ids.len() == 1 { path.wrap() } else { path.truncate_middle() });
    }
    let muted = |line: String| text(line).font(k.ty.ui).color(k.c.text_muted).wrap();
    if ids.len() > MOST_NAMED {
        paths = paths.child(muted(format!("and {} more", crate::format::count((ids.len() - MOST_NAMED) as u64))));
    }
    let mut body = col().key("confirm-body").gap(10.0).child(paths).child(muted(format!("This moves {what} ({total}) to the {BIN}. The space is free once you empty it.")));
    let lost = s.lost_with(ids);
    if lost > 0 {
        body = body.child(text(format!("This takes every copy of {}.", counted(lost as u64, "file"))).font(k.ty.ui).color(k.c.danger.fg).wrap());
    }
    if confirm.staying > 0 {
        body = body.child(muted(format!("{} must not be deleted and will stay.", counted(confirm.staying as u64, "selected item"))));
    }
    let body = body.child(
        row()
            .w_full()
            .pt(6.0)
            .gap(8.0)
            .child(spacer())
            .child(Button::new("Cancel").on_press(State::cancel_removal).build(k).key("confirm-cancel"))
            .child(
                Button::new(format!("Move to {BIN}"))
                    .variant(ButtonVariant::Danger)
                    .on_press(|s: &mut State| s.confirm_removal())
                    .build(k)
                    .key(CONFIRM_BUTTON),
            ),
    );
    Dialog::new("confirm", format!("Move to {BIN}?"))
        .open(true)
        .width(480.0)
        .fit()
        .body_padded(true)
        .click_outside(true)
        .on_close(State::cancel_removal)
        .child(body)
        .build(k, layer);
}
