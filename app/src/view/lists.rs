//! The lists beside the map.

use std::borrow::Cow;
use std::sync::atomic::Ordering;

use blood_tree_engine::cleanup::Safety;
use blood_tree_engine::duplicates::MatchBy;
use blood_tree_engine::kind::Kind;
use blood_tree_engine::scan::{Flags, NodeId, ROOT, Tree};
use blood_tree_engine::snapshot::ChangeKind;
use rune::{Align, Anim, Color, DragItem, El, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Cell, Kit, SegmentedControl, Table, TableColumn, TableRowNesting};

use crate::format::{bytes, change, count, counted, date, percent};
use crate::state::{Row, RowContent, State, item_of_key};
use crate::{icons, theme};

/// The font of other systems is wider than that of Windows.
const DATE_WIDTH: f32 = if cfg!(windows) { 88.0 } else { 112.0 };

/// The window writes these keys itself, so they always name an item.
fn node(key: &str) -> NodeId {
    item_of_key(key).unwrap_or(ROOT)
}

/// How rows show what is selected. The table itself knows of one row only.
#[derive(Clone, Copy)]
struct RowLook {
    selected: Color,
    hovered: Color,
    focus: Color,
    surface: Color,
}

impl RowLook {
    fn new(k: &Kit) -> RowLook {
        let style = theme::table(k);
        RowLook { selected: style.selected, hovered: style.stripe.mix(style.selected, 0.5), focus: k.c.text_base.alpha(0.45), surface: k.c.page }
    }

    fn item(self, s: &State, id: NodeId, key: &str, el: El) -> El {
        let selection = s.selection();
        let is_selected = selection.contains(id);
        let (fill, hovered) = if is_selected { (self.selected, self.selected) } else { (Color::TRANSPARENT, self.hovered) };
        let el = draggable(self.menu(key, el), is_selected && selection.len() > 1, self.surface).fill(fill).hover(hovered).hover_motion(Anim::INSTANT, Anim::INSTANT);
        // Shows where the keyboard is when the selection alone does not.
        if selection.current() == Some(id) && selection.only() != Some(id) { el.outline(1.0, -1.0, self.focus) } else { el }
    }

    fn group(self, key: &str, el: El) -> El {
        self.menu(key, el).press_on_down()
    }

    fn menu(self, key: &str, el: El) -> El {
        let key = key.to_owned();
        el.on_secondary_press(move |s: &mut State, at, tx| {
            s.aim_at_row(&key);
            super::open_item_menu(s, at, tx);
        })
    }
}

/// Lets a row take the selected files along to other programs. Like in Explorer, pressing one of several
/// selected rows keeps them all until the button comes up, because a drag may follow.
pub fn draggable(el: El, is_one_of_several: bool, surface: Color) -> El {
    let el = if is_one_of_several { el } else { el.press_on_down() };
    el.drag_out(move |s: &State| Some(s.selected_paths().into_iter().fold(DragItem::new().allow_move().opaque(surface), DragItem::file)))
}

/// Enter or a double click on an item. Two quick clicks with Ctrl or Shift only select.
fn open_row(s: &mut State, _: &str, tx: &mut Tx) {
    if !tx.mods().shift && !tx.mods().cmd {
        s.open_selected();
    }
}

fn number(title: &'static str, id: &'static str, width: f32) -> TableColumn {
    TableColumn::new(id, title).width(width).min(56.0).align(Align::End)
}

/// Name with the colour its tile has in the map, or a folder glyph.
fn name_cell(s: &State, tree: &Tree, id: NodeId, k: &Kit) -> Cell {
    let info = tree.info(id);
    let note = if s.is_leaving(id) {
        Some("being deleted")
    } else if tree.is_unreadable(id) {
        Some("no access")
    } else if tree.is_link(id) {
        Some("link")
    } else if tree.is_hard_link(id) {
        Some("counted elsewhere")
    } else if info.flags.has(Flags::OFFLINE) {
        Some("in the cloud")
    } else {
        None
    };
    let dim = note.is_some() || info.flags.has(Flags::HIDDEN);
    let mark = if tree.is_dir(id) {
        icon(&icons::FOLDER, 14.0).color(k.c.icon_faint)
    } else {
        el().size(14.0, 14.0).center().child(el().size(9.0, 9.0).radius(1.0).fill(theme::kind(Kind::of(tree.name(id)))))
    };
    let ink = if dim { k.c.text_muted } else { k.c.text_base };
    let mut cell = row().grow(1.0).min_w(0.0).gap(6.0).items_center().child(mark).child(text(super::map::short_name(tree, id)).font(k.ty.ui).color(ink).truncate());
    if let Some(note) = note {
        cell = cell.child(text(note).font(k.ty.small).color(k.c.text_faint));
    }
    Cell::el(cell)
}

/// A percentage on top of a bar that fills the cell.
fn share_cell(share: f32, width: f32, k: &Kit) -> Cell {
    Cell::el(
        el()
            .w(width)
            .h(17.0)
            .items_center()
            .child(el().absolute(0.0, 0.0).w(width * share.clamp(0.0, 1.0)).h(17.0).fill(theme::bar(k)))
            .child(spacer())
            .child(text(percent(share)).font(theme::numbers(k.ty.ui)).color(k.c.text_base).px(5.0)),
    )
}

pub fn folders(s: &State, k: &Kit) -> El {
    let (kit, look) = (k.clone(), RowLook::new(k));
    Table::new(
        |s: &State| &s.folders,
        |s: &mut State| &mut s.folders,
        |s: &State| s.rows.len(),
        |s: &State, i| Cow::Borrowed(s.rows[i].key.as_str()),
    )
    .name("Folders")
    .style(theme::table(k))
    .column(TableColumn::new("name", "Name").flex(1.0).min(130.0).sortable())
    .column(TableColumn::new("share", "% of parent").width(92.0).resizable(false))
    .column(number("Size", "allocated", 82.0).sortable())
    .column(number("Files", "files", 76.0).sortable())
    .column(number("Modified", "modified", DATE_WIDTH).sortable())
    .cell(move |s: &State, i, column| {
        let (Some(report), RowContent::Item(id)) = (&s.report, s.rows[i].content) else { return Cell::text("") };
        let tree = &report.tree;
        match column {
            "name" => name_cell(s, tree, id, &kit),
            "share" => share_cell(if id == ROOT { 1.0 } else { report.share(id) }, 76.0, &kit),
            "allocated" => Cell::text(bytes(tree.allocated(id))),
            "files" if tree.is_dir(id) => Cell::text(count(u64::from(tree.files(id)))).muted(),
            "modified" => Cell::text(date(tree.info(id).modified)).muted(),
            _ => Cell::text(""),
        }
    })
    .row_nesting(|s: &State, i| {
        let RowContent::Item(id) = s.rows[i].content else { return TableRowNesting::new(0, None) };
        let has_children = s.tree().is_some_and(|t| !t.children(id).is_empty());
        TableRowNesting::new(s.rows[i].depth, has_children.then(|| s.expanded.contains(&id)))
    })
    .row(move |s: &State, i, el| match s.rows[i].content {
        RowContent::Item(id) => look.item(s, id, &s.rows[i].key, el),
        RowContent::Group(_) => look.group(&s.rows[i].key, el),
    })
    .on_toggle(|s: &mut State, key, open, _| s.set_expanded(node(key), open))
    .on_sort(|s: &mut State, column, dir, _| s.set_sort(column, dir))
    .on_select(|s: &mut State, key, tx| s.press_row(key, tx.mods()))
    .on_open(open_row)
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
}

/// The folder that holds an item, relative to the folder that was scanned.
fn parent_path(tree: &Tree, id: NodeId) -> String {
    let names = std::iter::successors(tree.parent(id), |&at| tree.parent(at)).take_while(|&at| at != ROOT).map(|at| tree.name(at));
    let mut names: Vec<&str> = names.collect();
    names.reverse();
    names.join(std::path::MAIN_SEPARATOR_STR)
}

pub fn path_cell(path: String, k: &Kit) -> Cell {
    Cell::el(row().grow(1.0).min_w(0.0).child(text(path).font(k.ty.ui).color(k.c.text_muted).truncate_middle()))
}

pub fn files(s: &State, k: &Kit) -> El {
    let summary = match (&s.search_error, &s.matches) {
        (Some(error), _) => text(error.clone()).font(k.ty.small).color(k.c.danger.fg).truncate(),
        (None, Some(m)) if m.total == 0 => text("No matches").font(k.ty.small).color(k.c.text_muted),
        (None, Some(m)) => {
            let shown = if m.ids.len() < m.total { format!(", showing the largest {}", count(m.ids.len() as u64)) } else { String::new() };
            text(format!("{} using {}{shown}", counted(m.total as u64, "match").replace("matchs", "matches"), bytes(m.bytes)))
                .font(theme::numbers(k.ty.small))
                .color(k.c.text_muted)
        }
        (None, None) => {
            let (shown, all) = (s.match_keys.len() as u64, s.tree().map_or(0, |tree| u64::from(tree.files(ROOT))));
            let title = if shown < all { format!("The {} largest files", count(shown)) } else { counted(all, "file") };
            text(title).font(k.ty.small).color(k.c.text_muted)
        }
    };
    let (kit, look) = (k.clone(), RowLook::new(k));
    let table = Table::new(
        |s: &State| &s.files,
        |s: &mut State| &mut s.files,
        |s: &State| s.match_keys.len(),
        |s: &State, i| Cow::Borrowed(s.match_keys[i].as_str()),
    )
    .name("Files")
    .style(theme::table(k))
    .column(TableColumn::new("name", "Name").flex(1.0).min(110.0).sortable())
    .column(TableColumn::new("folder", "Folder").flex(1.0).min(105.0).sortable())
    .column(number("Size", "allocated", 82.0).sortable())
    .column(number("Modified", "modified", DATE_WIDTH).sortable())
    .cell(move |s: &State, i, column| {
        let Some(tree) = s.tree() else { return Cell::text("") };
        let id = node(&s.match_keys[i]);
        match column {
            "name" => name_cell(s, tree, id, &kit),
            "folder" => path_cell(parent_path(tree, id), &kit),
            "allocated" => Cell::text(bytes(tree.allocated(id))),
            _ => Cell::text(date(tree.info(id).modified)).muted(),
        }
    })
    .row(move |s: &State, i, el| {
        let key = &s.match_keys[i];
        look.item(s, node(key), key, el)
    })
    .on_sort(|s: &mut State, column, dir, _| s.set_sort(column, dir))
    .on_select(|s: &mut State, key, tx| s.press_row(key, tx.mods()))
    .on_open(open_row)
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    with_note(summary, table, k)
}

fn with_note(note: El, table: El, k: &Kit) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(row().w_full().h(34.0).px(super::EDGE).items_center().child(note.shrink()))
        .child(super::line(k))
        .child(table)
}

pub fn types(s: &State, k: &Kit) -> El {
    // Keys start with a dot, so files without an extension still have a key.
    let kit = k.clone();
    Table::new(
        |s: &State| &s.types,
        |s: &mut State| &mut s.types,
        |s: &State| s.report.as_ref().map_or(0, |r| r.types.len()),
        |s: &State, i| Cow::Owned(s.report.as_ref().map_or_else(String::new, |r| format!(".{}", r.types[i].extension))),
    )
    .name("File types")
    .style(theme::table(k))
    .column(TableColumn::new("type", "Type").flex(1.0).min(100.0))
    .column(TableColumn::new("kind", "Kind").width(100.0))
    .column(TableColumn::new("share", "% of total").width(92.0).resizable(false))
    .column(number("Size", "allocated", 82.0))
    .column(number("Files", "files", 84.0))
    .cell(move |s: &State, i, column| {
        let Some(report) = &s.report else { return Cell::text("") };
        let t = &report.types[i];
        match column {
            "type" => {
                let name = if t.extension.is_empty() { "no extension".to_owned() } else { format!(".{}", t.extension) };
                Cell::el(
                    row()
                        .w_full()
                        .gap(7.0)
                        .items_center()
                        .child(el().size(10.0, 10.0).radius(1.0).fill(theme::kind(t.kind)))
                        .child(text(name).font(kit.ty.ui).color(kit.c.text_base).truncate()),
                )
            }
            "kind" => Cell::text(t.kind.label()).muted(),
            "share" => share_cell(t.bytes as f32 / report.tree.allocated(ROOT).max(1) as f32, 76.0, &kit),
            "allocated" => Cell::text(bytes(t.bytes)),
            _ => Cell::text(count(t.files)).muted(),
        }
    })
    .row(|_: &State, _, el| el.press_on_down())
    .on_select(|s: &mut State, _, _| s.redraw_map())
    .on_open(|s: &mut State, key, _| s.search_for(if key == "." { "*.".to_owned() } else { format!("*{key}") }))
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
}

fn message(title: String, detail: &str, k: &Kit) -> El {
    col()
        .w_full()
        .grow(1.0)
        .center()
        .gap(4.0)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
        .child(text(detail).font(k.ty.ui).color(k.c.text_muted))
}

fn nesting(rows: &[Row], i: usize, is_open: impl Fn(usize) -> bool) -> TableRowNesting {
    match rows[i].content {
        RowContent::Group(g) => TableRowNesting::new(0, Some(is_open(g))),
        RowContent::Item(_) => TableRowNesting::new(1, None),
    }
}

fn group_of(key: &str) -> Option<usize> {
    key.strip_prefix('g')?.parse().ok()
}

pub fn duplicates(s: &State, k: &Kit) -> El {
    let by = [MatchBy::NameAndSize, MatchBy::Content];
    let picker = SegmentedControl::new(&["Name and size", "Contents"], by.iter().position(|b| *b == s.match_by))
        .label("Compare files by")
        .help(1, "Reads the files to be certain. Slower, but it never confuses two different files.")
        .segment_size(112.0, 22.0)
        .on_pick(move |s: &mut State, i, _| s.set_match_by(by[i]))
        .build(k);
    let Some(groups) = &s.duplicates.groups else {
        let (done, total) = (s.duplicate_progress.0.load(Ordering::Relaxed), s.duplicate_progress.1.load(Ordering::Relaxed));
        let detail = if total > 0 { format!("{} of {} read", bytes(done), bytes(total)) } else { String::new() };
        return with_note(picker, message("Looking for duplicates".into(), &detail, k), k);
    };
    let wasted: u64 = groups.iter().map(|g| g.wasted()).sum();
    let note = row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(picker)
        .child(text(format!("{} in extra copies", bytes(wasted))).font(theme::numbers(k.ty.small)).color(k.c.text_muted).truncate());
    if groups.is_empty() {
        return with_note(note, message("No duplicate files of at least 1 MB".into(), "Smaller files are skipped.", k), k);
    }
    let (kit, look) = (k.clone(), RowLook::new(k));
    let table = Table::new(
        |s: &State| &s.duplicates.table,
        |s: &mut State| &mut s.duplicates.table,
        |s: &State| s.duplicates.rows.len(),
        |s: &State, i| Cow::Borrowed(s.duplicates.rows[i].key.as_str()),
    )
    .name("Duplicates")
    .style(theme::table(k))
    .column(TableColumn::new("name", "Name").flex(1.0).min(100.0))
    .column(number("Copies", "copies", 60.0))
    .column(number("Size", "each", 78.0))
    .column(number("Wasted", "extra", 78.0))
    .cell(move |s: &State, i, column| {
        let (Some(tree), Some(groups)) = (s.tree(), &s.duplicates.groups) else { return Cell::text("") };
        match (s.duplicates.rows[i].content, column) {
            (RowContent::Group(g), "name") => name_cell(s, tree, groups[g].ids[0], &kit),
            (RowContent::Group(g), "copies") => Cell::text(count(groups[g].ids.len() as u64)).muted(),
            (RowContent::Group(g), "each") => Cell::text(bytes(groups[g].size)).muted(),
            (RowContent::Group(g), _) => Cell::text(bytes(groups[g].wasted())),
            (RowContent::Item(id), "name") => path_cell(parent_path(tree, id), &kit),
            _ => Cell::text(""),
        }
    })
    .row_nesting(|s: &State, i| nesting(&s.duplicates.rows, i, |g| s.duplicates.expanded.contains(&g)))
    .row(move |s: &State, i, el| match s.duplicates.rows[i].content {
        RowContent::Item(id) => look.item(s, id, &s.duplicates.rows[i].key, el),
        RowContent::Group(_) => look.group(&s.duplicates.rows[i].key, el),
    })
    .on_toggle(|s: &mut State, key, _, _| group_of(key).into_iter().for_each(|g| s.toggle_group(g)))
    .on_select(|s: &mut State, key, tx| s.press_row(key, tx.mods()))
    .on_open(|s: &mut State, key, tx| match group_of(key) {
        Some(g) => s.toggle_group(g),
        None => open_row(s, key, tx),
    })
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    with_note(note, table, k)
}

pub fn cleanup(s: &State, k: &Kit) -> El {
    let Some(groups) = &s.cleanup.groups else {
        return message("Looking for things you may not need".into(), "", k);
    };
    if groups.is_empty() {
        return message("Nothing obvious to clean up".into(), "No caches, build output or leftovers were found here.", k);
    }
    let note = text("Suggestions only. Nothing is moved until you choose it.").font(k.ty.small).color(k.c.text_muted);
    let (kit, look) = (k.clone(), RowLook::new(k));
    let mut style = theme::table(k);
    style.row_height = 44.0;
    let table = Table::new(
        |s: &State| &s.cleanup.table,
        |s: &mut State| &mut s.cleanup.table,
        |s: &State| s.cleanup.rows.len(),
        |s: &State, i| Cow::Borrowed(s.cleanup.rows[i].key.as_str()),
    )
    .name("Clean up")
    .style(style)
    .column(TableColumn::new("name", "What").flex(1.0).min(130.0))
    .column(TableColumn::new("safety", "If removed").width(104.0))
    .column(number("Size", "allocated", 82.0))
    .cell(move |s: &State, i, column| {
        let (Some(tree), Some(groups)) = (s.tree(), &s.cleanup.groups) else { return Cell::text("") };
        match (s.cleanup.rows[i].content, column) {
            (RowContent::Group(g), "name") => Cell::el(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(text(groups[g].title.clone()).font(kit.ty.ui_medium).color(kit.c.text_base).truncate())
                    .child(text(groups[g].detail.clone()).font(kit.ty.small).color(kit.c.text_muted).truncate()),
            ),
            (RowContent::Group(g), "safety") if groups[g].ids.is_empty() => Cell::text("Do not delete").muted(),
            (RowContent::Group(g), "safety") => Cell::text(match groups[g].safety {
                Safety::Safe => "Nothing lost",
                Safety::Rebuildable => "Rebuilt later",
                Safety::Review => "Look first",
            })
            .muted(),
            (RowContent::Group(g), _) => Cell::text(bytes(groups[g].bytes)),
            (RowContent::Item(id), "name") => Cell::el(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(text(tree.name(id)).font(kit.ty.ui).color(kit.c.text_base).truncate())
                    .child(text(parent_path(tree, id)).font(kit.ty.small).color(kit.c.text_muted).truncate_middle()),
            ),
            (RowContent::Item(id), "safety") if s.is_leaving(id) => Cell::text("Being moved").muted(),
            (RowContent::Item(id), "allocated") => Cell::text(bytes(tree.allocated(id))),
            _ => Cell::text(""),
        }
    })
    .row_nesting(|s: &State, i| nesting(&s.cleanup.rows, i, |g| s.cleanup.expanded.contains(&g)))
    .row(move |s: &State, i, el| match s.cleanup.rows[i].content {
        RowContent::Item(id) => look.item(s, id, &s.cleanup.rows[i].key, el),
        RowContent::Group(_) => look.group(&s.cleanup.rows[i].key, el),
    })
    .on_toggle(|s: &mut State, key, _, _| group_of(key).into_iter().for_each(|g| s.toggle_group(g)))
    .on_select(|s: &mut State, key, tx| s.press_row(key, tx.mods()))
    .on_open(|s: &mut State, key, tx| match group_of(key) {
        Some(g) => s.toggle_group(g),
        None => open_row(s, key, tx),
    })
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    with_note(note, table, k)
}

/// What is different from an earlier scan.
pub fn changes(s: &State, k: &Kit) -> El {
    let Some(comparison) = &s.comparison else { return el() };
    let total: i64 = s.tree().map_or(0, |t| t.allocated(ROOT) as i64) - comparison.before as i64;
    let note = text(format!("{} since {}", change(total), comparison.since)).font(theme::numbers(k.ty.small)).color(k.c.text_muted);
    if comparison.changes.is_empty() {
        return with_note(note, message("Nothing changed".into(), "Both scans hold the same files.", k), k);
    }
    let (kit, look) = (k.clone(), RowLook::new(k));
    let mut style = theme::table(k);
    style.row_height = 40.0;
    let table = Table::new(
        |s: &State| &s.changes,
        |s: &mut State| &mut s.changes,
        |s: &State| s.comparison.as_ref().map_or(0, |c| c.changes.len()),
        |_: &State, i| Cow::Owned(i.to_string()),
    )
    .name("Changes")
    .style(style)
    .column(TableColumn::new("name", "Name").flex(1.0).min(130.0))
    .column(TableColumn::new("kind", "What").width(74.0))
    .column(number("Before", "before", 80.0))
    .column(number("Now", "after", 80.0))
    .column(number("Change", "delta", 88.0))
    .cell(move |s: &State, i, column| {
        let Some(c) = s.comparison.as_ref().and_then(|c| c.changes.get(i)) else { return Cell::text("") };
        match column {
            "name" => {
                let name = c.path.file_name().map_or_else(|| c.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                let folder = c.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                Cell::el(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(name).font(kit.ty.ui).color(kit.c.text_base).truncate())
                        .child(text(folder).font(kit.ty.small).color(kit.c.text_muted).truncate_middle()),
                )
            }
            "kind" => Cell::text(match c.kind {
                ChangeKind::Added => "New",
                ChangeKind::Removed => "Gone",
                ChangeKind::Grown => "Larger",
                ChangeKind::Shrunk => "Smaller",
            })
            .muted(),
            "before" => Cell::text(bytes(c.before)).muted(),
            "after" => Cell::text(bytes(c.after)).muted(),
            _ => Cell::text(change(c.delta())),
        }
    })
    .row(move |s: &State, i, el| match s.comparison.as_ref().and_then(|c| c.ids[i]) {
        Some(id) => look.item(s, id, &i.to_string(), el),
        None => el.press_on_down(),
    })
    .on_select(|s: &mut State, key, tx| s.press_row(key, tx.mods()))
    .on_open(open_row)
    .scroll_bar_styled(theme::scroll_bar(k))
    .build(s, k)
    .grow(1.0)
    .min_h(0.0);
    with_note(note, table, k)
}
