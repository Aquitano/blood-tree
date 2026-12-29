use std::fs;
use std::path::Path;

use blood_tree_engine::index::{Excluded, Index, Source, Volume};
use blood_tree_engine::scan::Tree;
use rune::Mods;

use super::keeping::{follow, teller};
use super::*;

/// Lists a folder as if it were a drive, and follows the real drive it is on.
fn listing(root: &Path) -> (State, Arc<Live>) {
    let volume = Volume::at_end(root.display().to_string());
    let source = Source { volume, tree: Tree::scan(root, |_| true).unwrap() };
    let live = Arc::new(Live::new(Index::new(vec![source], |_, _| false), Excluded::default(), root.join("index")));
    let mut state = State::new();
    state.finder.shared.set_live(Some(live.clone()));
    state.finder.status = Status::Ready;
    state.open_finder(true);
    let (follower, shared, send) = (live.clone(), state.finder.shared.clone(), state.finder.sender());
    std::thread::spawn(move || follow(&follower, &shared, send));
    (state, live)
}

fn wait(state: &mut State, what: &str, is_done: impl Fn(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !is_done(state) {
        assert!(Instant::now() < deadline, "{what}");
        state.poll();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_selection_stays_on_its_file_while_the_list_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
    let folder = root.join("folder");
    fs::create_dir(&folder).unwrap();
    for name in ["b.txt", "c.txt", "d.txt"] {
        fs::write(folder.join(name), name).unwrap();
    }
    let (mut state, live) = listing(&root);
    state.finder.text = TextEdit::new(".txt");
    state.search_everything();
    wait(&mut state, "the files are found", |s| s.finder.total == 3);
    state.finder.press_row("1", Mods::NONE);
    state.finder.table.select("1");
    assert_eq!(state.finder.selected_paths(), [folder.join("c.txt")]);

    // Writing the index gives every item a new number.
    fs::write(folder.join("a.txt"), b"a").unwrap();
    wait(&mut state, "a new file is listed", |s| s.finder.total == 4);
    live.save_with(&teller(&state.finder.shared, state.finder.sender())).unwrap();
    fs::write(folder.join("a2.txt"), b"a").unwrap();
    wait(&mut state, "another file is listed", |s| s.finder.total == 5);
    assert_eq!(state.finder.selected_paths(), [folder.join("c.txt")]);
    assert_eq!(state.finder.table.cursor(), Some("3"));

    fs::remove_file(folder.join("c.txt")).unwrap();
    wait(&mut state, "the file is gone from the list", |s| s.finder.total == 4);
    assert!(state.finder.selection.is_empty() && state.finder.table.cursor().is_none());
    live.stop();
}

#[test]
fn what_is_gone_or_out_of_the_list_cannot_be_picked_and_disks_have_to_stay() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let root = PathBuf::from(root.display().to_string().trim_start_matches(r"\\?\"));
    fs::create_dir_all(root.join("distro")).unwrap();
    for name in ["a.txt", "b.txt", "distro/EXT4.vhdx"] {
        fs::write(root.join(name), name).unwrap();
    }
    let (mut state, live) = listing(&root);
    state.search_everything();
    wait(&mut state, "everything is found", |s| s.finder.total == 5);
    let pick = |state: &mut State, name: &str| {
        let at = (0..state.finder.ids.len()).find(|&at| state.finder.row(at).is_some_and(|row| row.name == name)).unwrap();
        state.finder.press_row(&at.to_string(), Mods::NONE);
    };
    for name in ["EXT4.vhdx", "distro"] {
        pick(&mut state, name);
        state.ask_to_remove();
        assert!(state.finder.confirming.is_none() && state.error.take().is_some(), "{name}");
    }
    pick(&mut state, "a.txt");
    state.ask_to_remove();
    assert_eq!(state.finder.confirming.take().unwrap().paths, [root.join("a.txt")]);

    // As when the index is written while a file goes.
    let gone = state.finder.ids[0];
    let (from, new_ids) = (state.finder.numbering, (0..=state.finder.ids.iter().copied().max().unwrap()).map(|id| if id == gone { ItemId::MAX } else { id }).collect::<Vec<_>>());
    assert!(state.finder.renumber(from, from, &new_ids));
    state.finder.select_all();
    assert_eq!((state.finder.total, state.finder.selected_paths().len()), (4, 4));

    // An answer that no longer lists what was picked while it was on its way.
    let kept = state.finder.ids[1];
    state.finder.land(Answer { ids: vec![kept], total: 1, took: Duration::ZERO, numbering: from, is_new: false });
    assert_eq!(state.finder.selection.sorted(), [kept]);
    live.stop();
}

#[test]
fn a_close_that_was_on_its_way_does_not_end_a_program_that_promised_its_window() {
    let mut state = State::new();
    state.finder.promised = Some(Instant::now());
    assert!(!state.close_window() && !state.finder.is_ending);
    state.finder.promised = Instant::now().checked_sub(Duration::from_secs(5));
    assert!(state.close_window() && state.finder.is_ending);
}

#[test]
fn what_was_set_is_kept_when_the_program_is_stopped_by_force() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("settings.json");
    let kept = |fits: fn(&Settings) -> bool| (0..200).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        fits(&Settings::load(&file))
    });
    let mut state = State::with_settings(Settings::default(), Some(file.clone()));
    view::pick_more(&mut state, "background");
    assert!(kept(|settings| !settings.keeps_in_tray));
    view::pick_more(&mut state, "background");
    assert!(kept(|settings| settings.keeps_in_tray));
}
