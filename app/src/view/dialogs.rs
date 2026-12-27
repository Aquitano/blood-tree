//! Questions and help in front of the page.

use rune::{El, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit};

use super::FILE_MANAGER;
use crate::format::{bytes, counted};
use crate::state::{BIN, CONFIRM_BUTTON, FAST_BUTTON, NORMAL_BUTTON, REMEMBER_BOX, State};

pub fn speed_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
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
                .on_toggle(State::toggle_remembered)
                .build(k)
                .key(REMEMBER_BOX),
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

pub fn keys_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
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

pub fn confirm_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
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
