use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn bt(folder: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bt")).current_dir(folder).args(args).output().unwrap()
}

fn json(folder: &Path, args: &[&str]) -> Value {
    let output = bt(folder, args);
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn sample() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir_all(data.join("films")).unwrap();
    fs::write(data.join("films/holiday.mp4"), vec![1u8; 200_000]).unwrap();
    fs::write(data.join("copy.mp4"), vec![1u8; 200_000]).unwrap();
    fs::write(data.join("notes.txt"), vec![2u8; 9_000]).unwrap();
    dir
}

#[test]
fn a_snapshot_and_a_csv_answer_like_the_folder() {
    let dir = sample();
    json(dir.path(), &["snapshot", "data", "-o", "a.btsnap", "--json"]);
    assert!(bt(dir.path(), &["export", "data", "-o", "a.csv"]).status.success());

    let query = ["find", "kind:video larger:100k", "--json"];
    let live = json(dir.path(), &[&query[..], &["data"]].concat());
    assert_eq!((live["total"].as_u64(), live["items"].as_array().map(Vec::len)), (Some(2), Some(2)));
    for from in ["a.btsnap", "a.csv"] {
        assert_eq!(json(dir.path(), &[&query[..], &["--from", from]].concat())["items"], live["items"], "{from}");
    }
    let films = json(dir.path(), &["--from", "a.btsnap", "--json", "films"]);
    assert_eq!(films["scan"]["files"], 1);
    assert_eq!(json(dir.path(), &["dupes", "data", "--min-size", "1k", "--json"])["groups"][0]["paths"].as_array().unwrap().len(), 2);

    fs::write(dir.path().join("data/new.bin"), vec![3u8; 50_000]).unwrap();
    let diff = json(dir.path(), &["diff", "a.btsnap", "data", "--json"]);
    assert_eq!((&diff["total"], &diff["changes"][0]["kind"]), (&1.into(), &"added".into()));
}

#[test]
fn failures_have_their_own_exit_codes() {
    let dir = sample();
    let mistake = bt(dir.path(), &["find", "a >=huge", "data"]);
    assert_eq!(mistake.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&mistake.stderr).contains("a >=huge\n    ^^^^^^"));
    assert_eq!(bt(dir.path(), &["missing"]).status.code(), Some(1));

    fs::write(dir.path().join("keep.csv"), "mine").unwrap();
    assert_eq!(bt(dir.path(), &["export", "data", "-o", "keep.csv"]).status.code(), Some(1));
    assert_eq!(fs::read_to_string(dir.path().join("keep.csv")).unwrap(), "mine");
}

/// On Windows the index is the one of the whole user, which a window may be using.
#[cfg(unix)]
#[test]
fn a_search_knows_what_changed_since_the_index_was_built() {
    let dir = sample();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_bt")).current_dir(dir.path()).env("BLOOD_TREE_INDEX", dir.path().join("live.index")).args(args).output().unwrap();
        (output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    assert_eq!(run(&["index", "--status"]).0, Some(1), "there is none yet");
    let built = run(&["index", "data", "--json"]);
    assert_eq!(built.0, Some(0), "{built:?}");
    let state: Value = serde_json::from_str(&built.1).unwrap();
    assert_eq!((&state["items"], &state["drives"][0]["state"]), (&5.into(), &"live".into()));

    let films = dir.path().canonicalize().unwrap().join("data/films");
    fs::rename(films.join("holiday.mp4"), films.join("summer.mp4")).unwrap();
    fs::write(films.parent().unwrap().join("notes.txt"), b"short now").unwrap();
    let rows = |query: &str| {
        let found: Value = serde_json::from_str(&run(&["search", query, "--json"]).1).unwrap();
        found["items"].as_array().unwrap().iter().map(|row| (row["path"].as_str().unwrap().to_owned(), row["size"].as_u64().unwrap())).collect::<Vec<_>>()
    };
    assert_eq!(rows("holiday"), []);
    assert_eq!(rows("films/ size:>100k"), [(films.join("summer.mp4").display().to_string(), 200_000)]);
    assert_eq!(rows("notes")[0].1, 9);
    assert_eq!(run(&["search", "size:nonsense"]).0, Some(2));
}
