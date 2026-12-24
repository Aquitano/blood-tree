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
