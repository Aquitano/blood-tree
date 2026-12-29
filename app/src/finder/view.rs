//! The search page: what to find on top, everything that matches below.

use std::borrow::Cow;

use blood_tree_engine::index::Health;
use blood_tree_engine::kind::Kind;
use blood_tree_engine::scan::Flags;
use rune::{Align, Anim, Color, El, Key, KeyEvent, Mods, PopupAnchor, PopupItem, PopupMenu, TextEdit, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Cell, Checkbox, Dialog, Kit, SegmentedControl, Table, TableColumn, TextInput};

use super::{FIELD, REMOVE_BUTTON, Removal, Row, Setup, Status, TABLE};
use crate::format::{bytes, count, counted, date_time};
use crate::state::{BIN, State};
use crate::view::menu::{self, Item, key_text};
use crate::view::{EDGE, STATUS, TOP_BAR, line, lists, more_button};
use crate::{icons, theme};

/// The page with its dialogs, while it is open.
pub fn page(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    s.finder.is_open.then(|| {
        dialogs(s, k, layer);
        view(s, k)
    })
}

fn view(s: &State, k: &Kit) -> El {
    let finder = &s.finder;
    let body = match (&finder.building, &finder.setup, finder.status) {
        (Some(_), Some(_), _) => building(s, k),
        (None, Some(_), _) => setup(s, k),
        (_, None, Status::Elsewhere) => note("Another blood-tree window with administrator rights is using the index. Close it and try again.", k),
        (_, None, Status::Loading | Status::Missing) => el().w_full().grow(1.0),
        (_, None, Status::Ready) => list(s, k),
    };
    col().key("finder").w_full().h_full().child(top_bar(s, k)).child(line(k)).child(body).child(line(k)).child(status(s, k))
}

/// Switches between the search and what uses the space of a disk.
pub fn switch(s: &State, k: &Kit) -> El {
    SegmentedControl::icons_only(&[("Search", &icons::SEARCH), ("Disk usage", &icons::DRIVE)], Some(usize::from(!s.finder.is_open)))
        .label("Page")
        .help(0, "Search all drives")
        .help(1, "What uses the space of a disk")
        .segment_size(34.0, 24.0)
        .on_pick(|s: &mut State, picked, _| s.open_finder(picked == 0))
        .build(k)
        .shrink_by(0.0)
        .key("pages")
}

/// What the start page offers besides a scan.
pub fn start_rows(k: &Kit) -> Option<El> {
    let title = text("Find a file").font(k.ty.body_medium).color(k.c.text_base).pb(8.0);
    Some(col().w_full().child(title).child(line(k)).child(search_row(k)).child(line(k).mb(22.0)))
}

fn search_row(k: &Kit) -> El {
    row()
        .key("search-row")
        .role("button")
        .label("Search all drives")
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(34.0)
        .px(6.0)
        .gap(12.0)
        .items_center()
        .hover(k.c.hover)
        .child(el().w(20.0).center().child(icon(&icons::SEARCH, 16.0).color(k.c.icon_muted)))
        .child(text("Search all drives").w(210.0).font(k.ty.ui).color(k.c.text_base))
        .child(text("by name, size or date, as you type").font(k.ty.small).color(k.c.text_muted))
        .on_press(|s: &mut State| s.open_finder(true))
}

fn note(line: &'static str, k: &Kit) -> El {
    col().w_full().grow(1.0).center().child(text(line).font(k.ty.ui).color(k.c.text_muted))
}

fn top_bar(s: &State, k: &Kit) -> El {
    let mut field = TextInput::new(&s.finder.text)
        .label("Search all drives")
        .placeholder("Search all drives, e.g. *.mp4 size:>1gb dm:lastweek")
        .leading_icon(&icons::SEARCH)
        .width(None)
        .on_edit(|s: &mut State| &mut s.finder.text)
        .on_key_preview(field_key)
        .on_change(|s: &mut State, _| s.search_everything());
    if !s.finder.text.text.is_empty() {
        field = field.clear_button().on_action(|s: &mut State, tx| {
            clear(s);
            tx.focus(FIELD, true);
        });
    }
    row()
        .key("finder-bar")
        .w_full()
        .h(TOP_BAR)
        .px(EDGE)
        .gap(8.0)
        .items_center()
        .fill(theme::chrome(k))
        .child(switch(s, k))
        .child(el().grow(1.0).min_w(0.0).child(field.build(k).w_full().key(FIELD)))
        .child(more_button(k))
}

fn clear(s: &mut State) {
    s.finder.text = TextEdit::default();
    s.search_everything();
}

/// The keys that leave the field for the list. The field would keep them to itself.
fn field_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape if !s.finder.text.text.is_empty() => clear(s),
        Key::Escape => tx.close_window(),
        Key::Enter | Key::Down => {
            s.focus = Some(TABLE);
            if s.finder.selection.is_empty() {
                s.finder.move_to_first_row(tx);
            }
        }
        _ => return false,
    }
    true
}

/// Takes a key while this page shows. The dialogs have had theirs.
pub(super) fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Command('f') => {
            s.focus = Some(FIELD);
            tx.select_all_text(FIELD);
            return true;
        }
        Key::Function(1) => {
            s.finder.shows_syntax = true;
            return true;
        }
        Key::Function(5) => {
            s.finder.rebuild();
            return true;
        }
        _ if tx.text_focused() => return false,
        _ => {}
    }
    match &event.key {
        Key::Enter if event.mods.alt => s.show_properties(),
        Key::Enter if event.mods.cmd => s.reveal_selected(),
        Key::Delete => s.ask_to_remove(),
        Key::Escape if s.error.is_some() => s.error = None,
        Key::Escape => s.focus = Some(FIELD),
        Key::ContextMenu => open_menu_at_cursor(s, tx),
        Key::Function(10) if event.mods.shift => open_menu_at_cursor(s, tx),
        Key::Command('c') => s.copy_paths(tx),
        Key::Command('e') => s.reveal_selected(),
        Key::Command('a') => s.finder.select_all(),
        // Typing goes on with the search wherever the keyboard is.
        Key::Text(typed) => {
            let text = format!("{}{typed}", s.finder.text.text);
            s.finder.text = TextEdit::new(text);
            s.search_everything();
            s.focus = Some(FIELD);
        }
        _ => return false,
    }
    true
}

/// The table only reports a move, so End on the last row would leave several rows selected.
fn list_key(s: &mut State, event: &KeyEvent, _: &mut Tx) -> bool {
    let moves = matches!(event.key, Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown);
    if moves && event.mods == Mods::NONE {
        s.finder.select_current_only();
    }
    false
}

fn list(s: &State, k: &Kit) -> El {
    let kit = k.clone();
    let surface = k.c.page;
    let style = theme::table(k);
    let (selected, hovered, focus) = (style.selected, style.stripe.mix(style.selected, 0.5), k.c.text_base.alpha(0.45));
    let number = |title: &'static str, id: &'static str, width: f32| TableColumn::new(id, title).width(width).min(56.0).align(Align::End).sortable();
    let table = Table::new(
        |s: &State| &s.finder.table,
        |s: &mut State| &mut s.finder.table,
        |s: &State| s.finder.ids.len(),
        // The numbers of items change, and rows come and go, so only its place names a row.
        |_: &State, i| Cow::Owned(i.to_string()),
    )
    .name("Found")
    .style(style)
    .column(TableColumn::new("name", "Name").flex(1.0).min(140.0).sortable())
    .column(TableColumn::new("path", "Path").flex(1.4).min(140.0).sortable())
    .column(TableColumn::new("extension", "Type").width(64.0).min(44.0).sortable())
    .column(number("Size", "size", 82.0))
    .column(number("Modified", "modified", 128.0))
    .cell(move |s: &State, i, column| {
        let Some(row) = s.finder.row(i) else { return Cell::text("") };
        let is_dir = row.flags.has(Flags::DIR);
        match column {
            "name" => name_cell(&row, &kit),
            "path" => lists::path_cell(row.folder, &kit),
            "extension" => Cell::text(if is_dir { String::new() } else { row.name.rsplit_once('.').map_or_else(String::new, |(_, e)| e.to_lowercase()) }).muted(),
            "size" => Cell::text(bytes(row.size)),
            _ => Cell::text(date_time(row.modified)).muted(),
        }
    })
    .row(move |s: &State, i, el| {
        let id = s.finder.ids[i];
        let selection = &s.finder.selection;
        let (fill, hover) = if selection.contains(id) { (selected, selected) } else { (Color::TRANSPARENT, hovered) };
        let el = lists::draggable(el, selection.contains(id) && selection.len() > 1, surface);
        let el = el.fill(fill).hover(hover).hover_motion(Anim::INSTANT, Anim::INSTANT).on_secondary_press(move |s: &mut State, at, tx| {
            s.focus = Some(TABLE);
            s.finder.aim_at_row(i);
            open_item_menu(s, at, tx);
        });
        // Shows where the keyboard is when the selection alone does not.
        if selection.current() == Some(id) && selection.only() != Some(id) { el.outline(1.0, -1.0, focus) } else { el }
    })
    .on_sort(|s: &mut State, column, dir, _| s.sort_found(column, dir))
    .on_select(|s: &mut State, key, tx| {
        s.error = None;
        s.focus = Some(TABLE);
        s.finder.press_row(key, tx.mods());
    })
    .on_open(|s: &mut State, _, tx| {
        if !tx.mods().shift && !tx.mods().cmd {
            s.open_selected();
        }
    })
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    col().key("found-list").w_full().grow(1.0).min_h(0.0).on_key_preview(list_key).child(table)
}

fn name_cell(file: &Row, k: &Kit) -> Cell {
    let mark = if file.flags.has(Flags::DIR) {
        icon(&icons::FOLDER, 14.0).color(k.c.icon_faint)
    } else {
        el().size(14.0, 14.0).center().child(el().size(9.0, 9.0).radius(1.0).fill(theme::kind(Kind::of(&file.name))))
    };
    let ink = if file.flags.has(Flags::HIDDEN) { k.c.text_muted } else { k.c.text_base };
    Cell::el(row().grow(1.0).min_w(0.0).gap(6.0).items_center().child(mark).child(text(file.name.clone()).font(k.ty.ui).color(ink).truncate()))
}

fn status(s: &State, k: &Kit) -> El {
    let small = theme::numbers(k.ty.small);
    let finder = &s.finder;
    let bar = row().key("finder-status").w_full().h(STATUS).px(EDGE).gap(14.0).items_center().fill(theme::chrome(k));
    if let Some(error) = &s.error {
        return bar.child(text(error.clone()).grow(1.0).min_w(0.0).font(small).color(k.c.danger.fg).truncate()).child(
            Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.error = None).build(k).key("dismiss"),
        );
    }
    if finder.status != Status::Ready {
        return bar;
    }
    if let Some(error) = &finder.error {
        return bar.child(text(error.clone()).font(small).color(k.c.danger.fg).truncate());
    }
    let ink = |line: String, color: Color| text(line).font(small).color(color);
    let shown = if finder.ids.len() < finder.total { format!(", showing the first {}", count(finder.ids.len() as u64)) } else { String::new() };
    let mut bar = bar.child(ink(format!("{}{shown}, {:.1} ms", counted(finder.total as u64, "item"), finder.took.as_secs_f64() * 1e3), k.c.text_base));
    bar = match (finder.selection.len(), finder.described()) {
        (0, _) => bar.child(spacer()),
        (1, Some((path, file))) => bar.child(ink(format!("{path}    {}", bytes(file.size)), k.c.text_muted).grow(1.0).min_w(0.0).truncate_middle()),
        (several, _) => bar.child(ink(format!("{} selected", count(several as u64)), k.c.text_muted)).child(spacer()),
    };
    if let Some(building) = &finder.building {
        let files = building.progress.files;
        return bar.child(ink(if files == 0 { "Rebuilding the index".to_owned() } else { format!("Rebuilding the index, {} so far", counted(files, "file")) }, k.c.text_muted));
    }
    for (drive, health) in finder.troubled_drives() {
        bar = if health == Health::Away {
            bar.child(ink(format!("{drive} is not connected"), k.c.text_muted))
        } else {
            bar.child(ink(format!("{drive} changed too much while blood-tree was closed"), k.c.danger.fg))
                .child(Button::new("Rebuild").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.finder.rebuild()).build(k).key("rebuild"))
        };
    }
    bar
}

fn building(s: &State, k: &Kit) -> El {
    let Some(building) = &s.finder.building else { return el() };
    let p = building.progress;
    let detail = if p.files == 0 { "Waiting for administrator rights".to_owned() } else { format!("{} and {} so far", counted(p.files, "file"), counted(p.dirs, "folder")) };
    col()
        .w_full()
        .grow(1.0)
        .center()
        .child(
            col()
                .w(420.0)
                .gap(6.0)
                .child(text(format!("Reading {}", listed(&building.drives))).font(k.ty.body_medium).color(k.c.text_base))
                .child(text(detail).font(theme::numbers(k.ty.ui)).color(k.c.text_muted))
                .child(row().pt(8.0).child(Button::new("Cancel").on_press(|s: &mut State| s.finder.cancel_building()).build(k).key("cancel-building"))),
        )
}

fn setup(s: &State, k: &Kit) -> El {
    let Some(setup) = &s.finder.setup else { return el() };
    let muted = |line: String| text(line).font(k.ty.ui).color(k.c.text_muted).wrap();
    let mut page = col().key("setup").w(560.0).gap(10.0).child(
        text(if s.finder.live().is_some() { "Read the drives again" } else { "Find any file as you type" }).font(k.ty.body_medium).color(k.c.text_base),
    );
    if setup.drives.is_empty() {
        page = page.child(muted("This needs a built-in drive, and none can be read.".to_owned()));
        return col().w_full().grow(1.0).center().child(page);
    }
    page = page
        .child(muted(format!(
            "blood-tree reads all file names on {} once, then follows changes. With administrator rights, this takes seconds and Windows asks first. Without them, it opens every folder and can take a minute or more.",
            listed(&setup.drives)
        )))
        .child(text("Folders to skip").font(k.ty.ui).color(k.c.text_base).pt(6.0))
        .child(
            TextInput::new(&setup.folders)
                .label("Folders to skip")
                .placeholder(r"node_modules, C:\Windows")
                .width(Some(560.0))
                .on_edit(|s: &mut State| match &mut s.finder.setup {
                    Some(setup) => &mut setup.folders,
                    // The field only exists while there is one.
                    None => &mut s.finder.text,
                })
                .build(k)
                .key("leave-out"),
        )
        .child(toggle("Skip hidden files", "hidden", setup.hidden, |setup| setup.hidden = !setup.hidden, k))
        .child(toggle("Skip system files, such as the page file", "system", setup.system, |setup| setup.system = !setup.system, k));
    if let Some(error) = &setup.error {
        page = page.child(text(error.clone()).font(k.ty.ui).color(k.c.danger.fg).wrap());
    }
    let mut buttons = row().w_full().pt(8.0).gap(8.0);
    if s.finder.live().is_some() {
        buttons = buttons.child(Button::new("Cancel").on_press(|s: &mut State| s.finder.setup = None).build(k).key("cancel-setup"));
    }
    buttons = buttons
        .child(spacer())
        .child(Button::new("Read without administrator rights").on_press(|s: &mut State| s.finder.build(true)).build(k).key("build-slowly"))
        .child(Button::new("Read as administrator").variant(ButtonVariant::Contrast).on_press(|s: &mut State| s.finder.build(false)).build(k).key("build"));
    col().w_full().grow(1.0).center().child(page.child(buttons))
}

/// `C:, E: and F:`.
fn listed(drives: &[String]) -> String {
    match drives {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => drives.concat(),
    }
}

fn toggle(label: &'static str, key: &'static str, is_on: bool, flip: fn(&mut Setup), k: &Kit) -> El {
    Checkbox::new(is_on).label(label).on_toggle(move |s: &mut State| s.finder.setup.iter_mut().for_each(flip)).build(k).key(key)
}

fn open_item_menu(s: &mut State, at: impl Into<PopupAnchor>, tx: &mut Tx) {
    let paths = s.finder.selected_paths();
    if paths.is_empty() {
        return;
    }
    let only = s.finder.described();
    let special = match &only {
        Some((_, file)) if file.flags.has(Flags::DIR) => vec![Item::new("inside", "Search in this folder"), Item::new("scan", "Show what uses its space")],
        Some(_) => vec![Item::new("beside", "Search in the folder it is in")],
        None => Vec::new(),
    };
    let search_in = |s: &mut State, folder: &str| {
        s.finder.text = TextEdit::new(format!("\"{}\\\" ", folder.trim_end_matches('\\')));
        s.search_everything();
        s.focus = Some(FIELD);
    };
    let can_remove = s.finder.removal().is_ok();
    menu::open(s, paths, special, can_remove, at, tx, move |s, picked, _| match (picked, &only) {
        ("inside", Some((path, _))) => search_in(s, path),
        ("beside", Some((_, file))) => search_in(s, &file.folder),
        ("scan", Some((path, _))) => {
            s.open_finder(false);
            s.scan_picked(path.into());
        }
        _ => {}
    });
}

fn open_menu_at_cursor(s: &mut State, tx: &mut Tx) {
    if let Some(key) = s.finder.table.cursor() {
        open_item_menu(s, format!("rows/{key}"), tx);
    }
}

fn dialogs(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if let Some(removal) = &s.finder.confirming {
        confirm_dialog(removal, k, layer);
    }
    if s.finder.shows_syntax {
        syntax_dialog(k, layer);
    }
}

fn confirm_dialog(removal: &Removal, k: &Kit, layer: &mut Vec<El>) {
    const MOST_NAMED: usize = 5;
    let paths = &removal.paths;
    let muted = |line: String| text(line).font(k.ty.ui).color(k.c.text_muted).wrap();
    let mut named = col().gap(3.0);
    for path in paths.iter().take(MOST_NAMED) {
        let line = text(path.display().to_string()).font(k.ty.ui_medium).color(k.c.text_base);
        named = named.child(if paths.len() == 1 { line.wrap() } else { line.truncate_middle() });
    }
    if paths.len() > MOST_NAMED {
        named = named.child(muted(format!("and {} more", count((paths.len() - MOST_NAMED) as u64))));
    }
    let what = match (paths.len(), removal.folders) {
        (1, 0) => "the file".to_owned(),
        (1, _) => "the folder with everything in it".to_owned(),
        (all, 0) => counted(all as u64, "file"),
        (all, _) => format!("{} with everything in them", counted(all as u64, "item")),
    };
    let body = col()
        .key("remove-body")
        .gap(10.0)
        .child(named)
        .child(muted(format!("This moves {what} ({}) to the {BIN}. The space is free once you empty it.", bytes(removal.bytes))))
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .child(spacer())
                .child(Button::new("Cancel").on_press(State::cancel_removing_found).build(k).key("cancel-found"))
                .child(Button::new(format!("Move to {BIN}")).variant(ButtonVariant::Danger).on_press(|s: &mut State| s.remove_found()).build(k).key(REMOVE_BUTTON)),
        );
    Dialog::new("remove", format!("Move to {BIN}?")).open(true).width(480.0).fit().body_padded(true).click_outside(true).on_close(State::cancel_removing_found).child(body).build(k, layer);
}

fn syntax_dialog(k: &Kit, layer: &mut Vec<El>) {
    const SYNTAX: [(&str, &str); 19] = [
        ("report 2024", "Names that contain both words, in any order"),
        ("jpg | png    !draft", "Either word, and names without a word"),
        ("\"annual report\"    <a | b> c", "Words that belong together, and groups"),
        ("*.mp4    img_??.png", "Any characters, or exactly one each"),
        (r"C:\Users\ invoice", "Only below a folder"),
        ("ext:jpg;png    pic:  video:  doc:", "By extension, or by kind"),
        ("size:>1gb    size:10mb..50mb", "By size. A folder has the size of its contents"),
        ("dm:today    dm:lastweek    dm:>2025-06-01", "By the day it changed"),
        ("file:    folder:    empty:", "Only files, only folders, or empty folders"),
        (r"parent:C:\Temp    child:*.sln", "Directly in a folder, or folders that hold something"),
        ("childcount:>1000    parents:<3", "By how many items are inside, and how deep it lies"),
        ("dupe:    sizedupe:", "Same name, or same size, as another file"),
        ("content:invoice *.txt", "Text inside files, which reads each one"),
        ("regex:^img_\\d+    case:README    ww:cat", "Regular expression, exact case, whole word"),
        ("Enter    Ctrl+Enter", "Open, or show in Explorer"),
        ("Alt+Enter    Delete", "Properties, or move to the Recycle Bin"),
        ("Ctrl+C    Ctrl+A", "Copy the paths, or select everything"),
        ("F5", "Read the drives again"),
        ("Esc", "Clear the search, then close the window"),
    ];
    let body = col().key("syntax-body").gap(5.0).children(SYNTAX.map(|(what, meaning)| {
        row().w_full().child(text(what).w(270.0).font(k.ty.ui).color(k.c.text_base)).child(text(meaning).font(k.ty.ui).color(k.c.text_muted))
    }));
    Dialog::new("syntax", "What the search understands")
        .open(true)
        .width(660.0)
        .fit()
        .body_padded(true)
        .click_outside(true)
        .on_close(|s: &mut State| s.finder.shows_syntax = false)
        .child(body)
        .build(k, layer);
}

/// What belongs to the search in the menu with everything that is needed less often.
pub fn more_items(s: &State, menu: PopupMenu) -> PopupMenu {
    if !s.finder.is_open {
        return menu;
    }
    const HOTKEYS: [&str; 3] = ["ctrl+alt+space", "win+shift+f", "ctrl+alt+s"];
    let current = s.settings.hotkey.as_deref();
    let mut hotkeys = PopupMenu::new().item(PopupItem::new("hotkey-", "None").checked(current.is_none()));
    for keys in HOTKEYS.into_iter().chain(current.filter(|keys| !HOTKEYS.contains(keys))) {
        hotkeys = hotkeys.item(PopupItem::new(format!("hotkey-{keys}"), key_text(keys)).checked(current == Some(keys)));
    }
    menu.item(PopupItem::new("background", "Keep running in the tray").checked(s.settings.keeps_in_tray))
        .item(PopupItem::new("autostart", "Start with Windows").checked(s.starts_with_windows()))
        .submenu("Keys that open the search", hotkeys)
        .item(PopupItem::new("setup", "Folders to skip..."))
        .item(PopupItem::new("rebuild", "Rebuild the index").key_equivalent("f5".parse().expect("F5 is a key")).enabled(s.finder.live().is_some() && s.finder.building.is_none()))
        .separator()
}

pub fn pick_more(s: &mut State, picked: &str) {
    match picked {
        "background" => {
            s.set_background(!s.settings.keeps_in_tray);
            s.save_settings_soon();
        }
        "autostart" => s.toggle_autostart(),
        "setup" => s.finder.open_setup(),
        "rebuild" => s.finder.rebuild(),
        "syntax" => s.finder.shows_syntax = true,
        _ => {
            if let Some(keys) = picked.strip_prefix("hotkey-") {
                s.set_hotkey(Some(keys.to_owned()).filter(|keys| !keys.is_empty()));
                s.save_settings_soon();
            }
        }
    }
}
