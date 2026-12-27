//! What the keys do on the page for disk usage.

use rune::{Key, KeyEvent, Tx};

use crate::state::{CONFIRM_BUTTON, FAST_BUTTON, NORMAL_BUTTON, REMEMBER_BOX, State, Tab};
use crate::view;

pub fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if s.shows_keys {
        s.shows_keys = !matches!(event.key, Key::Escape | Key::Enter | Key::Function(1));
        return !s.shows_keys;
    }
    if s.choosing.is_some() {
        match event.key {
            Key::Enter if tx.focused() == Some(FAST_BUTTON) => s.scan_fast(),
            Key::Enter if tx.focused() == Some(NORMAL_BUTTON) => s.scan_normally(),
            Key::Enter if tx.focused() == Some(REMEMBER_BOX) => s.toggle_remembered(),
            Key::Enter | Key::Escape => s.choosing = None,
            _ => return false,
        }
        return true;
    }
    if s.confirming.is_some() {
        match event.key {
            Key::Enter if tx.focused() == Some(CONFIRM_BUTTON) => s.confirm_removal(),
            Key::Enter | Key::Escape => s.cancel_removal(),
            _ => return false,
        }
        return true;
    }
    if let Some(is_used) = s.finder_key(event, tx) {
        return is_used;
    }
    if event.key == Key::Function(1) {
        s.shows_keys = true;
        return true;
    }
    if s.job.is_some() || s.report.is_none() {
        let cancels = event.key == Key::Escape && s.job.is_some();
        if cancels {
            s.cancel_scan();
        }
        return cancels;
    }
    if tx.text_focused() {
        return on_command(s, event, tx);
    }
    let mods = event.mods;
    match &event.key {
        Key::Left if mods.alt => s.zoom_back(),
        Key::Right if mods.alt => s.zoom_forward(),
        Key::BrowserBack => s.zoom_back(),
        Key::BrowserForward => s.zoom_forward(),
        Key::Up if mods.alt => s.zoom_out(),
        Key::Backspace => s.zoom_out(),
        Key::Enter if mods.alt => s.show_properties(),
        Key::Delete => s.ask_to_remove(),
        Key::Escape if s.error.is_some() => s.error = None,
        Key::Escape => s.clear_selection(),
        Key::ContextMenu => view::open_menu_at_cursor(s, tx),
        Key::Function(10) if mods.shift => view::open_menu_at_cursor(s, tx),
        Key::Command('c') => s.copy_paths(tx),
        Key::Command('e') => s.reveal_selected(),
        Key::Command('a') => s.select_all(),
        // As in WizTree. No file name worth typing starts with them.
        Key::Text(text) if text == "+" => s.zoom_to_selected(),
        Key::Text(text) if text == "-" => s.zoom_out(),
        Key::Text(text) => s.jump_to(text, tx),
        _ => return on_command(s, event, tx),
    }
    true
}

/// Keys that work wherever the keyboard is.
fn on_command(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Command('f') => {
            s.open_tab(Tab::Files);
            tx.focus("search", true);
        }
        Key::Function(5) => s.rescan(),
        Key::Command(c @ '1'..='5') => {
            s.open_tab(Tab::ALL[c as usize - '1' as usize]);
            s.focus_list();
        }
        _ => return false,
    }
    true
}
