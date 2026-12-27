//! The right-click menu of files. On Windows it is Explorer's, with our own items on top.

use std::path::PathBuf;

use rune::{PopupAnchor, PopupItem, PopupMenu, Tx};

use super::FILE_MANAGER;
use crate::format::count;
use crate::state::{BIN, State};

pub struct Item {
    id: &'static str,
    title: String,
    /// The keys that do the same, or nothing.
    keys: &'static str,
    is_enabled: bool,
}

impl Item {
    pub fn new(id: &'static str, title: impl Into<String>) -> Item {
        Item { id, title: title.into(), keys: "", is_enabled: true }
    }

    fn keys(self, keys: &'static str) -> Item {
        Item { keys, ..self }
    }
}

/// Opens the menu for the selected files. `special` are the items of the list they are in, which `pick` handles.
pub fn open(s: &mut State, paths: Vec<PathBuf>, special: Vec<Item>, can_remove: bool, at: impl Into<PopupAnchor>, tx: &mut Tx, pick: impl Fn(&mut State, &str, &mut Tx) + Send + 'static) {
    let is_one = paths.len() == 1;
    let several = |one: &str, many: &str| if is_one { one.to_owned() } else { many.replace('#', &count(paths.len() as u64)) };
    let mut first = vec![Item::new("open", several("Open", "Open # items")).keys("enter"), Item::new("reveal", format!("Show in {FILE_MANAGER}")).keys("mod+e")];
    let mut last = vec![Item::new("path", several("Copy path", "Copy # paths")).keys("mod+c")];
    if is_one {
        first.push(Item::new("terminal", "Open terminal here"));
    }
    if is_one && cfg!(target_os = "macos") {
        last.push(Item::new("properties", "Properties").keys("alt+enter"));
    }
    let remove = Item::new("trash", several(&format!("Move to {BIN}..."), &format!("Move # items to {BIN}..."))).keys("delete");
    let groups = vec![first, special, last, vec![Item { is_enabled: can_remove, ..remove }]];
    let on_pick = move |s: &mut State, picked: &str, tx: &mut Tx| match picked {
        "open" => s.open_selected(),
        "reveal" => s.reveal_selected(),
        "terminal" => s.open_terminal(),
        "path" => s.copy_paths(tx),
        "properties" => s.show_properties(),
        "trash" => s.ask_to_remove(),
        picked => pick(s, picked, tx),
    };
    #[cfg(windows)]
    explorer(s, paths, groups, at.into(), tx, on_pick);
    #[cfg(not(windows))]
    ours(s, groups, at.into(), tx, on_pick);
}

fn ours(_: &mut State, groups: Vec<Vec<Item>>, at: PopupAnchor, tx: &mut Tx, on_pick: impl Fn(&mut State, &str, &mut Tx) + 'static) {
    let mut menu = PopupMenu::new();
    for (at, group) in groups.into_iter().filter(|group| !group.is_empty()).enumerate() {
        if at > 0 {
            menu = menu.separator();
        }
        for Item { id, title, keys, is_enabled } in group {
            let item = PopupItem::new(id, title).enabled(is_enabled).destructive(id == "trash");
            menu = menu.item(match keys.parse() {
                Ok(shortcut) => item.key_equivalent(shortcut),
                Err(_) => item,
            });
        }
    }
    tx.popup_menu(menu, at, move |s: &mut State, picked, tx| {
        if let Some(picked) = picked {
            on_pick(s, picked, tx);
        }
    });
}

#[cfg(windows)]
fn explorer(s: &mut State, paths: Vec<PathBuf>, groups: Vec<Vec<Item>>, at: PopupAnchor, tx: &mut Tx, on_pick: impl Fn(&mut State, &str, &mut Tx) + Send + 'static) {
    use blood_tree_engine::{elevation, shell_menu};

    let app = s.finder.app().filter(|_| !elevation::is_elevated());
    // Explorer's items would start programs with the rights of this one.
    let Some(app) = app else { return ours(s, groups, at, tx, on_pick) };
    let title = |item: &Item| if item.keys.is_empty() { item.title.clone() } else { format!("{}\t{}", item.title, key_text(item.keys)) };
    let item = |item: Item| shell_menu::Item { title: title(&item), id: item.id.to_owned(), is_enabled: item.is_enabled };
    let groups = groups.into_iter().map(|group| group.into_iter().map(item).collect()).collect();
    let show = move |at| {
        shell_menu::show(paths, groups, at, move |picked| {
            app.update(move |s, tx| match picked {
                Ok(picked) => on_pick(s, &picked, tx),
                Err(error) => s.error = Some(error.to_string()),
            });
        });
    };
    match at {
        PopupAnchor::Point(x, y) => show((x, y)),
        PopupAnchor::Key(row) => tx.read_layout(row, move |_: &mut State, place, _| show(place.map_or((0.0, 0.0), |[x, y, _, h]| (x + h, y + h)))),
    }
}

/// `mod+e` as people write it.
#[cfg(windows)]
pub fn key_text(keys: &str) -> String {
    let word = |key: &str| if key == "mod" { "Ctrl".to_owned() } else { key[..1].to_uppercase() + &key[1..] };
    keys.split('+').map(word).collect::<Vec<_>>().join("+")
}
