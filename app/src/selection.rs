//! Which items of a list are selected, by the rules of a list in Windows.

use std::collections::HashSet;

use blood_tree_engine::scan::{NodeId, Tree};
use rune::Mods;

#[derive(Default)]
pub struct Selection {
    ids: HashSet<NodeId>,
    /// Where a range starts.
    anchor: Option<NodeId>,
    /// The item picked last, from which the keyboard goes on.
    current: Option<NodeId>,
}

impl Selection {
    pub fn contains(&self, id: NodeId) -> bool {
        self.ids.contains(&id)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn current(&self) -> Option<NodeId> {
        self.current
    }

    /// The selected item, when it is the only one.
    pub fn only(&self) -> Option<NodeId> {
        self.ids.iter().next().copied().filter(|_| self.ids.len() == 1)
    }

    pub fn sorted(&self) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = self.ids.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// The selected items that are not inside another selected one.
    pub fn topmost(&self, tree: &Tree) -> Vec<NodeId> {
        let mut ids = self.sorted();
        ids.retain(|&id| !std::iter::successors(tree.parent(id), |&up| tree.parent(up)).any(|up| self.contains(up)));
        ids
    }

    pub fn clear(&mut self) {
        *self = Selection::default();
    }

    pub fn set(&mut self, ids: impl IntoIterator<Item = NodeId>) {
        self.ids = ids.into_iter().collect();
    }

    /// Goes on from `id` without selecting it.
    pub fn move_to(&mut self, id: NodeId) {
        (self.anchor, self.current) = (Some(id), Some(id));
    }

    /// Takes a click or an arrow key that landed on `id`. `listed` holds the list's items from top to
    /// bottom, and only matters while Shift is held.
    pub fn pick(&mut self, id: NodeId, mods: Mods, listed: &[NodeId]) {
        let place = |wanted: Option<NodeId>| listed.iter().position(|&at| Some(at) == wanted);
        let range = place(self.anchor).zip(place(Some(id))).filter(|_| mods.shift).map(|(from, to)| &listed[from.min(to)..=from.max(to)]);
        let is_toggle = mods.cmd && range.is_none();
        if !mods.cmd {
            self.ids.clear();
        }
        match range {
            Some(range) => self.ids.extend(range),
            None if is_toggle && self.ids.remove(&id) => {}
            None => {
                self.ids.insert(id);
            }
        }
        if range.is_none() {
            self.anchor = Some(id);
        }
        self.current = Some(id);
    }

    /// Drops what `keep` maps to nothing and renames the rest.
    pub fn renumber(&mut self, keep: impl Fn(NodeId) -> Option<NodeId>) {
        self.ids = self.ids.iter().filter_map(|&id| keep(id)).collect();
        self.anchor = self.anchor.and_then(&keep);
        self.current = self.current.and_then(&keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_follow_the_rules_of_a_windows_list() {
        let listed = [10, 7, 3, 8, 5];
        let (shift, ctrl) = (Mods { shift: true, ..Mods::NONE }, Mods { cmd: true, ctrl: true, ..Mods::NONE });
        let mut selection = Selection::default();
        let mut pick = |id, mods| {
            selection.pick(id, mods, &listed);
            selection.sorted()
        };
        assert_eq!(pick(7, Mods::NONE), [7]);
        assert_eq!(pick(8, shift), [3, 7, 8]);
        assert_eq!(pick(10, shift), [7, 10], "a second range starts at the same item");
        assert_eq!(pick(5, ctrl), [5, 7, 10]);
        assert_eq!(pick(7, ctrl), [5, 10]);
        assert_eq!(pick(8, Mods { shift: true, ..ctrl }), [3, 5, 7, 8, 10], "Ctrl+Shift adds a range");
        assert_eq!(pick(3, Mods::NONE), [3]);
    }
}
