//! The first page: every drive with how full it is.

use std::path::PathBuf;

use blood_tree_engine::volumes::{Volume, VolumeKind};
use rune::{El, ScrollSpec, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Button, Kit, ScrollBar};

use crate::finder;
use crate::format::bytes;
use crate::state::State;
use crate::{icons, theme};

/// `Windows (C:)`, the way the system names a drive.
pub fn name(v: &Volume) -> String {
    let root = v.root.display().to_string();
    let short = if cfg!(windows) { root.trim_end_matches('\\') } else { &root };
    match v.label.as_str() {
        "" if cfg!(windows) => format!("Local Disk ({short})"),
        "" => short.to_owned(),
        label => format!("{label} ({short})"),
    }
}

pub fn meter(share: f32, width: f32, height: f32, k: &Kit) -> El {
    let nearly_full = share > 0.9;
    let fill = if nearly_full { theme::accent(k.dark) } else { k.c.text_base.alpha(0.55) };
    el().w(width).h(height).radius(1.0).fill(k.c.text_base.alpha(0.13)).child(el().w(width * share.clamp(0.0, 1.0)).h(height).radius(1.0).fill(fill))
}

pub fn view(s: &State, k: &Kit) -> El {
    const WIDTH: f32 = 620.0;
    let mut page = col().key("start").w(WIDTH).children(finder::view::start_rows(k));
    page = page.child(text("Scan a drive").font(k.ty.body_medium).color(k.c.text_base).pb(8.0));
    for (i, volume) in s.volumes.iter().enumerate().filter(|(_, v)| v.kind != VolumeKind::Optical) {
        page = page.child(super::line(k)).child(drive(volume, i, k));
    }
    page = page.child(super::line(k)).child(text("Scan a folder").font(k.ty.body_medium).color(k.c.text_base).pt(22.0).pb(8.0));
    for (i, (label, path)) in places().into_iter().enumerate() {
        page = page.child(super::line(k)).child(place(label, path, i, k));
    }
    page = page.child(super::line(k)).child(
        row()
            .w_full()
            .pt(14.0)
            .gap(10.0)
            .items_center()
            .child(Button::new("Choose folder...").on_press(super::choose_folder).build(k).key("choose"))
            .child(Button::new("Open a saved scan...").on_press(|_: &mut State, tx: &mut Tx| super::pick_file(tx, State::open_saved)).build(k).key("open-saved"))
            .children(s.takes_drops().then(|| text("or drop a folder here").font(k.ty.ui).color(k.c.text_muted)))
            .child(spacer())
            .child(super::more_button(k)),
    );
    if let Some(error) = &s.error {
        page = page.child(text(error.clone()).font(k.ty.ui).color(k.c.danger.fg).pt(10.0));
    }
    col()
        .key("start-page")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(col().w_full().shrink_by(0.0).pt(48.0).pb(20.0).items_center().child(page))
        .scroll_bar_styled(theme::scroll_bar(k))
}

fn places() -> Vec<(&'static str, PathBuf)> {
    let known = [("Home", dirs::home_dir()), ("Downloads", dirs::download_dir()), ("Documents", dirs::document_dir()), ("App data", dirs::data_local_dir())];
    known.into_iter().filter_map(|(label, path)| Some((label, path?))).collect()
}

fn place(label: &'static str, path: PathBuf, index: usize, k: &Kit) -> El {
    row()
        .key(format!("place-{index}"))
        .role("button")
        .label(format!("Scan {label}"))
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(34.0)
        .px(6.0)
        .gap(12.0)
        .items_center()
        .hover(k.c.hover)
        .child(el().w(20.0).center().child(icon(&icons::FOLDER, 16.0).color(k.c.icon_muted)))
        .child(text(label).w(210.0).font(k.ty.ui).color(k.c.text_base))
        .child(text(path.display().to_string()).font(k.ty.small).color(k.c.text_muted).truncate_middle())
        .on_press(move |s: &mut State| s.scan_picked(path.clone()))
}

fn drive(v: &Volume, index: usize, k: &Kit) -> El {
    let root = v.root.clone();
    let filled = v.total.saturating_sub(v.free) as f32 / v.total.max(1) as f32;
    let kind = match v.kind {
        VolumeKind::Removable => "Removable",
        VolumeKind::Network => "Network",
        _ => "",
    };
    let numbers = theme::numbers(k.ty.ui);
    let space = if v.total == 0 { "Not responding".to_owned() } else { format!("{} free of {}", bytes(v.free), bytes(v.total)) };
    row()
        .key(format!("drive-{index}"))
        .role("button")
        .label(format!("Scan {}", name(v)))
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(34.0)
        .px(6.0)
        .gap(12.0)
        .items_center()
        .hover(k.c.hover)
        .on_press(move |s: &mut State| s.scan_picked(root.clone()))
        .child(el().w(20.0).center().child(icon(&icons::DRIVE, 16.0).color(k.c.icon_muted)))
        .child(
            row()
                .w(210.0)
                .gap(8.0)
                .items_center()
                .child(text(name(v)).font(k.ty.ui).color(k.c.text_base).truncate())
                .child(text(kind).font(k.ty.small).color(k.c.text_muted)),
        )
        .child(meter(filled, 190.0, 6.0, k))
        .child(spacer())
        .child(text(space).font(numbers).color(k.c.text_muted))
}
