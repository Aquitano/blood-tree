//! Asks the live index for what is typed, and takes in what its threads have to say.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use blood_tree_engine::elevation::ElevationError;
use blood_tree_engine::index::pipe::HelperError;
use blood_tree_engine::index::{ItemId, Order};
use blood_tree_engine::query::{Dialect, Query};

use super::{Answer, Finder, MOST_LISTED, Message, REFRESH, Status, program};

impl Finder {
    pub(super) fn search(&mut self, order: Order, is_new: bool) {
        self.stop.store(true, Ordering::Relaxed);
        self.is_stale = false;
        self.searched = Instant::now();
        if is_new {
            self.error = None;
        }
        let Some(live) = self.live().filter(|_| self.shared.is_shown.load(Ordering::Relaxed)) else { return };
        let query = match Query::parse_for(Dialect::Live, &self.text.text, SystemTime::now()) {
            Ok(query) => query,
            Err(error) => {
                self.searcher.cancel();
                self.error = Some(error.message);
                return;
            }
        };
        self.stop = Arc::new(AtomicBool::new(false));
        let stop = self.stop.clone();
        self.searcher.request((), move |()| {
            let index = live.read();
            let started = Instant::now();
            let found = index.search(&query, order, MOST_LISTED, &stop);
            let took = started.elapsed();
            Answer { ids: found.ids, total: found.total, took, numbering: index.numbering, is_new }
        });
    }

    pub(super) fn land(&mut self, answer: Answer) {
        self.searched = Instant::now();
        (self.ids, self.total, self.took) = (answer.ids, answer.total, answer.took);
        self.drawn.borrow_mut().clear();
        if answer.is_new {
            self.selection.clear();
            self.table.reset_selection();
            self.is_new = true;
        } else {
            self.keep_listed_selected();
        }
    }

    /// Nothing may stay selected out of sight.
    fn keep_listed_selected(&mut self) {
        if !self.selection.is_empty() {
            let listed: HashSet<ItemId> = self.ids.iter().copied().collect();
            self.selection.renumber(|id| listed.contains(&id).then_some(id));
        }
        match self.selection.current().and_then(|id| self.ids.iter().position(|&at| at == id)) {
            Some(row) => {
                let key = row.to_string();
                if self.table.cursor() != Some(&key) {
                    self.table.select(key);
                }
            }
            None => self.table.reset_selection(),
        }
    }

    /// Returns whether rows went, because a click on a list that still shows them would pick others.
    pub(super) fn renumber(&mut self, from: u64, to: u64, new_ids: &[ItemId]) -> bool {
        if from != self.numbering {
            return false;
        }
        let now = |id: ItemId| new_ids.get(id as usize).copied().filter(|&id| id != ItemId::MAX);
        let count = self.ids.len();
        self.ids = self.ids.iter().filter_map(|&id| now(id)).collect();
        self.selection.renumber(now);
        self.numbering = to;
        let has_fewer = self.ids.len() < count;
        if has_fewer {
            self.total -= count - self.ids.len();
            self.drawn.borrow_mut().clear();
            self.keep_listed_selected();
        }
        has_fewer
    }

    /// Takes in what the threads have to say. Returns whether anything visible changed.
    pub(super) fn poll(&mut self, order: Order) -> bool {
        let mut changed = false;
        while let Ok(message) = self.messages.1.try_recv() {
            changed |= !matches!(message, Message::Changed | Message::Renumbered { .. });
            match message {
                Message::Progress(progress) => {
                    if let Some(building) = &mut self.building {
                        building.progress = progress;
                    }
                }
                Message::Loaded(Ok(())) => self.take_on(order),
                // The drives were read again in the meantime.
                Message::Loaded(Err(_)) if self.live().is_some() => {}
                Message::Loaded(Err(error)) => {
                    self.status = Status::Missing;
                    // Without an index there is nothing to wait with in the tray. A window may just not be there yet.
                    if program::is_background() && self.promised.is_none() && self.app.as_ref().is_some_and(|app| !app.is_visible()) {
                        self.quit();
                    }
                    self.open_setup();
                    if let Some(setup) = &mut self.setup {
                        setup.error = Some(format!("The saved index cannot be used. {error}"));
                    }
                }
                Message::Built(Ok(())) => {
                    (self.building, self.setup) = (None, None);
                    self.take_on(order);
                }
                Message::Built(Err(error)) => {
                    self.building = None;
                    let error = match error {
                        HelperError::Cancelled => None,
                        HelperError::Elevation(ElevationError::Declined) => Some("Administrator rights were declined. The slower way works without them.".to_owned()),
                        error => Some(error.to_string()),
                    };
                    *self.setup.as_mut().map_or(&mut self.error, |setup| &mut setup.error) = error;
                }
                Message::Changed => self.is_stale = true,
                Message::Outdated => self.rebuild(),
                Message::Renumbered { from, to, new_ids } => changed |= self.renumber(from, to, &new_ids),
                Message::Unsaved(error) => self.error = Some(format!("The index could not be saved, so the next start has to read the drives again. {error}")),
            }
        }
        if let Some(answer) = self.searcher.take().or_else(|| self.early.take()) {
            match answer.numbering.cmp(&self.numbering) {
                std::cmp::Ordering::Equal => {
                    self.land(answer);
                    changed = true;
                }
                std::cmp::Ordering::Greater => self.early = Some(answer),
                std::cmp::Ordering::Less => self.search(order, answer.is_new),
            }
        }
        changed
    }

    fn take_on(&mut self, order: Order) {
        let Some(live) = self.live() else { return };
        let is_first = std::mem::replace(&mut self.status, Status::Ready) != Status::Ready;
        live.set_watched(self.shared.is_shown.load(Ordering::Relaxed));
        self.clear_list();
        self.numbering = live.read().numbering;
        self.search(order, is_first);
        self.wait_shortly();
    }

    /// Most searches are done by then, so the list changes in the same picture as what caused it.
    pub(super) fn wait_shortly(&self) {
        const PATIENCE: Duration = Duration::from_millis(15);
        while self.searcher.is_pending() && self.searched.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// How long until the list should be searched again, if it should.
    pub fn due(&self) -> Option<Duration> {
        let is_due = self.is_stale && !self.searcher.is_busy() && self.shared.is_shown.load(Ordering::Relaxed);
        is_due.then(|| REFRESH.max(self.took * 10).saturating_sub(self.searched.elapsed()))
    }
}
