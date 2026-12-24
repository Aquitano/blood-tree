//! The treemap and its header.

use std::path::Path;

use blood_tree_engine::kind::Kind;
use blood_tree_engine::scan::{NodeId, ROOT, Tree};
use rune::{Color, El, Mods, PopupItem, PopupMenu, Tx, col, el, icon, row, spacer, text};
use rune_kit::Kit;

use crate::format::bytes;
use crate::state::State;
use crate::treemap::{ColorBy, TITLE_HEIGHT, Tile, Titled};
use crate::{icons, theme};

const FILE_LABEL_MIN: (f32, f32) = (72.0, 34.0);
const MAX_FILE_LABELS: usize = 80;
const MAX_OUTLINES: usize = 500;

pub fn header(s: &State, k: &Kit) -> El {
    let Some(tree) = s.tree() else { return el() };
    let mut trail: Vec<NodeId> = std::iter::successors(Some(s.map.root), |&at| tree.parent(at)).collect();
    trail.reverse();
    let can_go_up = s.map.root != ROOT;
    let mut up = row()
        .key("up")
        .role("button")
        .label("Up one folder")
        .help("Up one folder (Backspace)")
        .size(24.0, 24.0)
        .center()
        .radius(k.radius.sm)
        .child(icon(&icons::UP, 14.0).color(if can_go_up { k.c.icon_base } else { k.c.icon_faint }));
    if can_go_up {
        up = up.hover(k.c.hover).on_press(State::zoom_out);
    }
    let mut path = row().key("crumbs").shrink().items_center();
    for (i, &id) in trail.iter().enumerate() {
        let current = i + 1 == trail.len();
        if i > 0 {
            path = path.child(text("\u{203A}").font(k.ty.ui).color(k.c.text_faint).px(3.0));
        }
        path = path.child(
            text(short_name(tree, id))
                .key(format!("crumb-{id}"))
                .role("button")
                .font(if current { k.ty.ui_medium } else { k.ty.ui })
                .color(if current { k.c.text_base } else { k.c.text_muted })
                .truncate_middle()
                // The folder that is shown gives up its name last.
                .shrink_by(if current { 0.05 } else { 1.0 })
                .on_press(move |s: &mut State| s.zoom_to(id)),
        );
    }
    let colors = match s.settings.color_by {
        ColorBy::Type => "Colour by type",
        ColorBy::Age => "Colour by age",
    };
    row().key("map-header").w_full().h(super::HEADER).pl(4.0).pr(super::EDGE).gap(10.0).items_center().child(row().shrink().gap(4.0).items_center().child(up).child(path)).child(spacer()).child(legend(s, k)).child(
        row()
            .key("color-by")
            .role("button")
            .focusable(true)
            .gap(4.0)
            .items_center()
            .on_press(|s: &mut State, tx: &mut Tx| {
                let by = s.settings.color_by;
                let mut menu = PopupMenu::new()
                    .item(PopupItem::new("type", "Colour by type").checked(by == ColorBy::Type))
                    .item(PopupItem::new("age", "Colour by age").checked(by == ColorBy::Age));
                if s.volume().is_some() {
                    menu = menu.separator().item(PopupItem::new("free", "Show free space").checked(s.settings.free_space));
                }
                tx.popup_menu(menu, "color-by", |s: &mut State, picked, _| match picked {
                    Some("type") => s.set_color_by(ColorBy::Type),
                    Some("age") => s.set_color_by(ColorBy::Age),
                    Some("free") => s.toggle_free_space(),
                    _ => {}
                });
            })
            .child(text(colors).font(k.ty.small).color(k.c.text_muted))
            .child(icon(&icons::DOWN, 11.0).color(k.c.icon_muted)),
    )
}

/// The name alone also for the folder that was scanned, whose full path is in the top bar.
pub(super) fn short_name(tree: &Tree, id: NodeId) -> &str {
    let name = tree.name(id);
    Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or(name)
}

/// What the largest areas of colour in the map mean.
fn legend(s: &State, k: &Kit) -> El {
    const ROOM: f32 = 560.0;
    let legend = row().key("legend").gap(12.0).items_center();
    let Some(report) = s.report.as_ref().filter(|_| s.map.size.0 >= ROOM) else { return legend };
    let entries: Vec<(Color, &str)> = match s.settings.color_by {
        ColorBy::Age => [(1.0, "Today"), (365.0, "A year ago"), (3650.0, "Older")].map(|(days, label)| (theme::age(days), label)).into(),
        ColorBy::Type => {
            let mut kinds = Kind::ALL;
            kinds.sort_by_key(|&kind| std::cmp::Reverse(report.kinds[kind as usize]));
            kinds.into_iter().take(4).filter(|&kind| report.kinds[kind as usize] > 0).map(|kind| (theme::kind(kind), kind.label())).collect()
        }
    };
    legend.children(entries.into_iter().map(|(color, label)| {
        row().gap(5.0).items_center().child(el().size(8.0, 8.0).radius(1.0).fill(color)).child(text(label).font(k.ty.small).color(k.c.text_muted))
    }))
}

pub fn map(s: &State, k: &Kit) -> El {
    let Some(tree) = s.tree() else { return el() };
    let drawn = &s.map.drawn;
    let mut map = el()
        .key("map")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .role("img")
        .label("Treemap")
        .on_layout_tx(|s: &mut State, [_, _, w, h], tx| s.resize_map(w, h, tx.scale()))
        .on_pointer_move_local(|s: &mut State, p, tx| {
            s.point_at(Some((p.x, p.y)));
            tx.live_only();
        })
        .on_hover_change(|s: &mut State, inside, tx| {
            if !inside {
                s.point_at(None);
            }
            tx.live_only();
        })
        .press_on_down()
        .on_press(|s: &mut State, tx: &mut Tx| {
            if let Some(id) = s.map.hovered {
                s.press_tile(id, tx.mods(), tx);
            }
        })
        .on_double_press(|s: &mut State, tx: &mut Tx| {
            if let Some(id) = s.map.hovered.filter(|_| tx.mods() == Mods::NONE) {
                s.zoom_to(id);
            }
        })
        .on_secondary_press(|s: &mut State, at, tx| {
            if let Some(id) = s.map.hovered {
                if !s.selection().contains(id) {
                    s.press_tile(id, Mods::NONE, tx);
                }
                super::open_item_menu(s, at, tx);
            }
        });

    // At its own size, so that labels and picture agree while a resized map is still being drawn.
    map = map.child(el().absolute(0.0, 0.0).size(drawn.size.0, drawn.size.1).pixels(&drawn.pixels));
    if let Some(([x, y, w, h], free)) = drawn.free {
        if w >= 56.0 && h >= 34.0 {
            let label = |line: String| text(line).font(theme::numbers(k.ty.small)).color(k.c.text_muted);
            let space = col().absolute(x, y).size(w, h).center();
            map = map.child(if w >= 100.0 { space.child(label(format!("{} free", bytes(free)))) } else { space.child(label(bytes(free))).child(label("free".to_owned())) });
        }
    }
    // A small file can fit in the file table, where it takes no space of its own.
    if drawn.size.0 > 0.0 && drawn.tiles.is_empty() && drawn.titled.is_empty() {
        let reason = if tree.children(s.map.root).is_empty() { "This folder is empty" } else { "Nothing in this folder takes up space on the disk" };
        map = map.child(col().absolute(0.0, 0.0).size(drawn.size.0, drawn.size.1).center().child(text(reason).font(k.ty.ui).color(k.c.text_muted)));
    }
    for titled in &drawn.titled {
        let t = titled.tile;
        let (ink, size_ink) = if titled.depth == 1 { (k.c.text_base, k.c.text_muted) } else { (k.c.text_muted, k.c.text_faint) };
        let size = bytes(tree.allocated(t.id));
        let roomy = t.w > 120.0;
        let mut title = row()
            .absolute(t.x + 5.0, t.y)
            .w(t.w - 9.0)
            .h(TITLE_HEIGHT)
            .gap(6.0)
            .items_center()
            .child(text(if t.w > 220.0 { chain(tree, titled) } else { tree.name(titled.outermost).to_owned() }).font(k.ty.small).color(ink).truncate());
        if roomy {
            title = title.child(text(size).font(theme::numbers(k.ty.small)).color(size_ink));
        }
        map = map.child(title);
    }
    let labelled = drawn.tiles.iter().filter(|t| t.w >= FILE_LABEL_MIN.0 && t.h >= FILE_LABEL_MIN.1).take(MAX_FILE_LABELS);
    for t in labelled {
        map = map.child(
            col()
                .absolute(t.x + 5.0, t.y + 3.0)
                .w(t.w - 9.0)
                .child(text(tree.name(t.id)).font(k.ty.small).color(Color::WHITE).truncate())
                .child(text(bytes(tree.allocated(t.id))).font(theme::numbers(k.ty.small)).color(Color::WHITE.alpha(0.78))),
        );
    }
    let outline = |t: Tile, width: f32| el().absolute(t.x, t.y).size(t.w, t.h).border(width, k.c.text_base);
    let selection = s.selection();
    if !selection.is_empty() {
        let selected = drawn.folders.iter().skip(1).chain(&drawn.tiles).filter(|t| selection.contains(t.id));
        map = map.children(selected.take(MAX_OUTLINES).map(|t| outline(*t, 2.0)));
    }
    map.child(el().key("hover-outline").absolute(0.0, 0.0).size(0.0, 0.0).border(1.0, k.c.text_base).live_rect(&s.map.outline))
}

/// The names from the outermost folder of a shared title strip to the innermost.
fn chain(tree: &Tree, titled: &Titled) -> String {
    let mut names = vec![tree.name(titled.tile.id)];
    let mut at = titled.tile.id;
    while at != titled.outermost
        && let Some(parent) = tree.parent(at)
    {
        names.push(tree.name(parent));
        at = parent;
    }
    names.reverse();
    names.join(" \u{203A} ")
}
