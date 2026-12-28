//! Builds the index, keeps it up to date in the background, and answers for it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use blood_tree_engine::index::pipe::{self, HelperError};
use blood_tree_engine::index::{self, Event, Excluded, Health, Live};
use blood_tree_engine::scan::Progress;
use rune::TextEdit;

use super::{Finder, Message, Status};

/// The choices before an index is built.
pub struct Setup {
    pub drives: Vec<String>,
    pub folders: TextEdit,
    pub hidden: bool,
    pub system: bool,
    pub error: Option<String>,
}

impl Setup {
    fn new(excluded: Excluded) -> Setup {
        Setup { drives: index::followed_drives(), folders: TextEdit::new(joined(&excluded.folders)), hidden: excluded.hidden, system: excluded.system, error: None }
    }

    fn excluded(&self) -> Excluded {
        Excluded { folders: separated(&self.folders.text), hidden: self.hidden, system: self.system }
    }
}

/// Folders as one line of text. A name that holds a separator gets quotes, which no name can hold.
fn joined(folders: &[String]) -> String {
    let quoted = |folder: &String| if folder.contains([',', ';']) { format!("\"{folder}\"") } else { folder.clone() };
    folders.iter().map(quoted).collect::<Vec<_>>().join(", ")
}

fn separated(text: &str) -> Vec<String> {
    let mut in_quotes = false;
    let folders = text.split(|c| {
        in_quotes ^= c == '"';
        !in_quotes && matches!(c, ',' | ';')
    });
    folders.map(|folder| folder.trim().trim_matches('"').trim().to_owned()).filter(|folder| !folder.is_empty()).collect()
}

pub struct Building {
    pub progress: Progress,
    pub drives: Vec<String>,
    is_cancelled: Arc<AtomicBool>,
}

/// What the threads that keep the index share with the window.
#[derive(Default)]
pub struct Shared {
    live: RwLock<Option<Arc<Live>>>,
    /// Nobody needs to hear of changes while there is no window.
    pub is_shown: AtomicBool,
}

impl Shared {
    pub fn live(&self) -> Option<Arc<Live>> {
        self.live.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn set_live(&self, live: Option<Arc<Live>>) -> Option<Arc<Live>> {
        std::mem::replace(&mut self.live.write().unwrap_or_else(PoisonError::into_inner), live)
    }

    /// Returns whether there was no index yet, and leaves a newer one alone.
    fn set_first(&self, live: &Arc<Live>) -> bool {
        let mut shared = self.live.write().unwrap_or_else(PoisonError::into_inner);
        let is_first = shared.is_none();
        shared.get_or_insert_with(|| live.clone());
        is_first
    }
}

impl Finder {
    /// Takes on the index of this user: loads it, follows the drives and answers `bt`. Returns whether
    /// no other process has done so already.
    pub fn start(&mut self) -> bool {
        let (shared, app) = (self.shared.clone(), self.app.clone());
        let on_show = move || {
            const PATIENCE: Duration = Duration::from_secs(2);
            let Some(app) = &app else { return false };
            let (answer, is_shown) = mpsc::channel();
            let open = app.clone();
            app.update(move |s, tx| {
                if !s.finder.is_ending {
                    s.show_window(tx);
                    open.open();
                    s.finder.promised = Some(Instant::now());
                    let _ = answer.send(true);
                }
            });
            // No answer comes from a program that is closing.
            is_shown.recv_timeout(PATIENCE).unwrap_or(false)
        };
        if pipe::serve(move || shared.live(), on_show).is_err() {
            self.status = Status::Elsewhere;
            return false;
        }
        self.status = Status::Missing;
        if let Some(file) = index::default_file().filter(|file| file.exists()) {
            self.status = Status::Loading;
            let (send, shared) = (self.sender(), self.shared.clone());
            std::thread::spawn(move || match Live::open(&file) {
                Ok(live) => {
                    let live = Arc::new(live);
                    // Someone may have had the drives read again in the meantime.
                    if shared.set_first(&live) {
                        // What changed since yesterday comes a moment later.
                        send(Message::Loaded(Ok(())));
                        let drives: Vec<String> = live.read().volumes.iter().map(|v| v.name.clone()).collect();
                        // Reading the drives again drops one that is not connected, so that is left to `F5`.
                        if drives.iter().all(|drive| Path::new(&format!("{drive}\\")).exists()) && !index::new_drives(&drives, &live.excluded).is_empty() {
                            send(Message::Outdated);
                        }
                        follow(&live, &shared, send);
                    }
                }
                Err(error) => send(Message::Loaded(Err(error.to_string()))),
            });
        }
        true
    }

    /// Asks what to list before the drives are read.
    pub fn open_setup(&mut self) {
        let excluded = self.live().map_or_else(Excluded::of_this_user, |live| live.excluded.clone());
        self.setup = Some(Setup::new(excluded));
    }

    /// Builds the index that the setup page describes.
    pub fn build(&mut self, without_admin: bool) {
        let Some(setup) = &mut self.setup else { return };
        setup.error = None;
        let (drives, excluded) = (setup.drives.clone(), setup.excluded());
        self.read_drives(drives, excluded, without_admin);
    }

    /// Reads the drives again, and new ones too, without asking for anything. The old index answers until that is done.
    pub fn rebuild(&mut self) {
        let Some(live) = self.live().filter(|_| self.building.is_none()) else { return };
        let names = live.read().volumes.iter().map(|v| v.name.clone()).collect::<Vec<_>>();
        // A drive that is not there would make the whole scan fail, and with it the drives that need one.
        let (away, drives): (Vec<_>, Vec<_>) = names.into_iter().zip(live.health()).partition(|(_, health)| *health == Health::Away);
        let drives: Vec<String> = drives.into_iter().map(|(name, _)| name).collect();
        for (drive, _) in away {
            self.error = Some(format!("{drive} is not connected, so it is left out. Connect it and build the index again to list it."));
        }
        self.read_drives(drives, live.excluded.clone(), true);
    }

    fn read_drives(&mut self, drives: Vec<String>, excluded: Excluded, without_admin: bool) {
        let Some(file) = index::default_file() else { return };
        let is_cancelled = Arc::new(AtomicBool::new(false));
        self.building = Some(Building { progress: Progress::default(), drives: drives.clone(), is_cancelled: is_cancelled.clone() });
        let (send, shared) = (self.sender(), self.shared.clone());
        std::thread::spawn(move || {
            // Here, because a network drive that is gone can hold this up for a second.
            let drives = [&drives[..], &index::new_drives(&drives, &excluded)].concat();
            let mut reported = Instant::now();
            let built = index::create(&file, &drives, &excluded, without_admin, |progress| {
                if reported.elapsed() >= Duration::from_millis(33) {
                    reported = Instant::now();
                    send(Message::Progress(progress));
                }
                !is_cancelled.load(Ordering::Relaxed)
            });
            match built {
                _ if is_cancelled.load(Ordering::Relaxed) => send(Message::Built(Err(HelperError::Cancelled))),
                Ok(live) => {
                    let live = Arc::new(live);
                    // From here on the old index is no longer written, so it cannot replace this one.
                    if let Some(old) = shared.set_live(Some(live.clone())) {
                        old.stop();
                    }
                    send(Message::Built(Ok(())));
                    if let Err(error) = live.save() {
                        send(Message::Unsaved(error.to_string()));
                    }
                    follow(&live, &shared, send);
                }
                Err(error) => send(Message::Built(Err(error))),
            }
        });
    }

    pub fn cancel_building(&mut self) {
        if let Some(building) = &self.building {
            building.is_cancelled.store(true, Ordering::Relaxed);
        }
    }

    /// Stops following and keeps what is known for the next start.
    pub fn finish(&mut self) {
        self.is_ending = true;
        self.cancel_building();
        self.tray = None;
        self.stop.store(true, Ordering::Relaxed);
        if let Some(live) = self.shared.set_live(None) {
            live.stop();
            // Without the file the next start only has more to catch up on.
            let _ = live.save();
        }
    }

    /// Drives that need attention.
    pub fn troubled_drives(&self) -> Vec<(String, Health)> {
        let Some(live) = self.live() else { return Vec::new() };
        let names: Vec<String> = live.read().volumes.iter().map(|v| v.name.clone()).collect();
        names.into_iter().zip(live.health()).filter(|(_, health)| *health != Health::Live).collect()
    }
}

/// Follows the drives and tells the window what it shows no longer holds.
pub fn follow(live: &Live, shared: &Shared, send: impl Fn(Message)) {
    live.follow(teller(shared, send));
}

pub fn teller(shared: &Shared, send: impl Fn(Message)) -> impl Fn(Event) {
    move |event| {
        let is_shown = shared.is_shown.load(Ordering::Relaxed);
        match event {
            Event::Outdated => send(Message::Outdated),
            Event::Changed if is_shown => send(Message::Changed),
            Event::Renumbered { from, to, new_ids } if is_shown => send(Message::Renumbered { from, to, new_ids }),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_survive_being_shown_as_text() {
        let folders = [".git", r"D:\a, b", r"C:\x;y", r"C:\Windows"].map(String::from);
        assert_eq!(separated(&joined(&folders)), folders);
        assert_eq!(separated(r#" a ;; "b c",, "#), ["a", "b c"]);
    }
}
