//! The window: top bar, lists on the left, treemap on the right, status line below.

mod lists;
mod map;
mod start;

use std::path::PathBuf;

use blood_tree_engine::actions;
use blood_tree_engine::saved;
use blood_tree_engine::scan::{NodeId, ROOT};
use rune::{Cursor, Cx, El, FileDialogOptions, FileDialogResult, Phase, PopupItem, PopupMenu, Spring, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, TextInput};

use crate::format::{bytes, counted};
use crate::state::{Job, State, Tab};
use crate::{icons, theme};

const TOP_BAR: f32 = 44.0;
const HEADER: f32 = 32.0;
const STATUS: f32 = 26.0;
const EDGE: f32 = 10.0;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let k = theme::kit(dark);
    let mut layer = Vec::new();
    let body = match (&s.job, &s.report) {
        (Some(job), _) => scanning(job, s, &k),
        (None, Some(_)) => results(s, &k),
        (None, None) => start::view(s, &k),
    };
    confirm_dialog(s, &k, &mut layer);
    let root = col()
        .w_full()
        .h_full()
        .fill(k.c.page)
        .motion(Spring::NONE)
        .instant_changes()
        // The map is painted for one theme, so a theme change has to reach the worker.
        .on_layout(move |s: &mut State, [_, _, w, _]| {
            s.width = w;
            s.set_dark(dark);
        })
        .on_drop_files(|s: &mut State, paths, _| {
            if let Some(folder) = paths.iter().find(|p| p.is_dir()) {
                s.start_scan(folder.clone());
            }
        })
        .child(body);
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
    let left = col().key("lists").grow(s.split).min_w(320.0).h_full().child(tabs(s, k)).child(line(k)).child(list);
    let right = col().key("map-side").grow(1.0 - s.split).min_w(240.0).h_full().child(map::header(s, k)).child(line(k)).child(map::map(s, k));
    let divider = el()
        .key("divider")
        .w(7.0)
        .h_full()
        .center()
        .cursor(Cursor::ResizeColumn)
        .child(el().w(1.0).h_full().fill(theme::rule(k)))
        .on_drag(|s: &mut State, drag, _| {
            if drag.phase == Phase::Down {
                drag.data = s.split;
            }
            s.split = (drag.data + drag.dx / s.width.max(1.0)).clamp(0.25, 0.75);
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

fn top_bar(s: &State, k: &Kit) -> El {
    let Some(tree) = s.tree() else { return el() };
    let root = tree.name(ROOT);
    let used = tree.allocated(ROOT);
    let volume = s.volumes.iter().find(|v| v.root.to_str() == Some(root));
    let mut place = row()
        .key("place")
        .role("button")
        .label("Choose another drive or folder")
        .focusable(true)
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .radius(k.radius.sm)
        .items_center()
        .hover(k.c.hover)
        .on_press(open_places)
        .child(icon(&icons::DRIVE, 16.0).color(k.c.icon_muted))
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
        .on_change(|s: &mut State, _| {
            s.search_changed();
            if s.tab != Tab::Files {
                s.open_tab(Tab::Files);
            }
        });
    if !s.search.text.is_empty() {
        search = search.clear_button();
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
        .child(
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
                .child(icon(&icons::MORE, 16.0).color(k.c.icon_muted)),
        )
        .child(spacer())
        .child(search.build(k).key("search"))
}

/// Everything about the scan as a whole that is needed less often.
fn open_more(s: &mut State, tx: &mut Tx) {
    let mut menu = PopupMenu::new()
        .item(PopupItem::new("compare", "Compare with an earlier scan..."))
        .item(PopupItem::new("save", "Save this scan..."))
        .item(PopupItem::new("open", "Open a saved scan or WizTree CSV..."))
        .separator()
        .item(PopupItem::new("csv", "Export as CSV..."));
    if s.can_elevate() {
        menu = menu.separator().item(PopupItem::new("elevate", "Restart as administrator..."));
    }
    let name = s.tree().map(saved::file_stem).unwrap_or_default();
    tx.popup_menu(menu, "more", move |s: &mut State, picked, tx| match picked {
        Some("compare") => pick_file(tx, State::compare_with),
        Some("open") => pick_file(tx, State::open_saved),
        Some("save") => save_as(tx, format!("{name}.btsnap"), State::save_snapshot),
        Some("csv") => save_as(tx, format!("{name}.csv"), State::export_csv),
        Some("elevate") => s.elevate(),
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
        Err(error) => s.error = Some(format!("{error:?}")),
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
                s.start_scan(root);
            }
        }
        None => {}
    });
}

pub(super) fn choose_folder(_: &mut State, tx: &mut Tx) {
    tx.open_folder(FileDialogOptions::default(), |s: &mut State, answer, _: &mut Tx| picked_path(s, answer, State::start_scan));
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
            .on_press(move |s: &mut State| s.open_tab(tab))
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
        return bar.child(text(error.clone()).font(small).color(k.c.danger.fg)).child(spacer()).child(
            Button::new("Dismiss").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.error = None).build(k).key("dismiss"),
        );
    }
    bar = bar.child(text(s.pointed.get().to_string()).key("pointed").grow(1.0).min_w(0.0).font(small).color(k.c.text_base).truncate_middle().live_text(&s.pointed));
    if let Some(notice) = &s.notice {
        bar = bar.child(muted(notice.clone()));
    }
    if !s.removed.is_empty() {
        bar = bar.child(muted("Totals are from before you removed items. Rescan to update them.".into()));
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
        .child(block.child(row().pt(8.0).child(Button::new("Cancel").on_press(|s: &mut State| s.job = None).build(k).key("cancel"))))
}

pub fn copy_path(s: &State, id: NodeId, tx: &mut Tx) {
    if let Some(tree) = s.tree() {
        tx.copy(tree.path(id).display().to_string());
    }
}

/// The right-click menu, the same for a row and a tile.
pub(super) fn open_item_menu(s: &mut State, id: NodeId, at: rune::PointerPress, tx: &mut Tx) {
    s.select(id);
    let Some(tree) = s.tree() else { return };
    let can_remove = s.can_remove(id);
    let mut menu = PopupMenu::new()
        .item(PopupItem::new("open", "Open"))
        .item(PopupItem::new("reveal", if cfg!(windows) { "Show in Explorer" } else if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in file manager" }))
        .item(PopupItem::new("terminal", "Open terminal here"))
        .separator();
    if tree.is_dir(id) {
        menu = menu.item(PopupItem::new("zoom", "Show in map")).item(PopupItem::new("scan", "Scan only this folder"));
    } else if let Some((_, extension)) = tree.name(id).rsplit_once('.') {
        menu = menu.item(PopupItem::new("same", format!("Find all .{} files", extension.to_lowercase())));
    }
    menu = menu
        .item(PopupItem::new("locate", "Show in folder list"))
        .separator()
        .item(PopupItem::new("path", "Copy path"))
        .item(PopupItem::new("properties", "Properties"))
        .separator()
        .item(PopupItem::new("trash", if cfg!(windows) { "Move to Recycle Bin..." } else { "Move to Trash..." }).enabled(can_remove).destructive(true));
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
        Some("open") => s.act(id, actions::open),
        Some("reveal") => s.act(id, actions::reveal),
        Some("terminal") => s.act(id, actions::terminal_here),
        // Its window belongs to the calling thread, so this one cannot go to a worker.
        Some("properties") => s.show_properties(id),
        Some("zoom") => s.zoom_to(id),
        Some("scan") => {
            if let Some(path) = s.tree().map(|t| t.path(id)) {
                s.start_scan(path);
            }
        }
        Some("locate") => s.reveal(id, tx),
        Some("path") => copy_path(s, id, tx),
        Some("same") => {
            let extension = s.tree().and_then(|t| t.name(id).rsplit_once('.').map(|(_, e)| e.to_lowercase()));
            s.search_for(format!("*.{}", extension.unwrap_or_default()));
        }
        Some("trash") => s.ask_to_remove(id),
        _ => {}
    });
}

fn confirm_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let (Some(id), Some(tree)) = (s.confirming, s.tree()) else { return };
    let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
    let what = if tree.is_dir(id) {
        format!("the folder with {}", counted(u64::from(tree.files(id)), "file"))
    } else {
        "the file".to_owned()
    };
    let body = col()
        .key("confirm-body")
        .gap(10.0)
        .child(text(tree.path(id).display().to_string()).font(k.ty.ui_medium).color(k.c.text_base).wrap())
        .child(
            text(format!("This moves {what} ({}) to the {bin}. The space is free once you empty it.", bytes(tree.allocated(id))))
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(8.0)
                .child(spacer())
                .child(Button::new("Cancel").on_press(|s: &mut State| s.confirming = None).build(k).key("confirm-cancel"))
                .child(
                    Button::new(format!("Move to {bin}"))
                        .variant(ButtonVariant::Danger)
                        .on_press(|s: &mut State| s.confirm_removal())
                        .build(k)
                        .key("confirm-remove"),
                ),
        );
    Dialog::new("confirm", format!("Move to {bin}?"))
        .open(true)
        .width(440.0)
        .click_outside(true)
        .on_close(|s: &mut State| s.confirming = None)
        .child(body)
        .build(k, layer);
}
