//! Asks the live index: the one of the running window, or else the one it saved.

use std::ffi::OsStr;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use blood_tree_engine::index::pipe::{self, Answer, HELPER_FLAG, Request};
use blood_tree_engine::index::{self, Excluded, Health, Live, Order};
use indicatif::HumanCount;

use crate::QueryMistake;
use crate::args::{Options, SortKey};
use crate::show::Show;
use crate::source::spinner;

/// Runs instead of everything else in the process that [`index`] starts as an administrator.
pub fn help_scanning() -> Option<ExitCode> {
    let args: Vec<_> = std::env::args_os().collect();
    let [_, flag, pipe] = args.as_slice() else { return None };
    if flag != OsStr::new(HELPER_FLAG) {
        return None;
    }
    let done = pipe.to_str().is_some_and(|pipe| pipe::run_helper(pipe).is_ok());
    Some(if done { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn file() -> Result<PathBuf> {
    index::default_file().ok_or_else(|| anyhow!("LOCALAPPDATA is not set, so there is no place for the index"))
}

/// The saved index with everything that happened since.
fn open_saved() -> Result<Live> {
    let file = file()?;
    if !file.exists() {
        bail!("No live index exists yet. Run bt index to build it");
    }
    let live = Live::open(&file).with_context(|| format!("{} cannot be used, so run bt index to build it again", file.display()))?;
    live.catch_up_once();
    Ok(live)
}

fn ask(request: &Request) -> Result<Answer> {
    let answer = match pipe::ask(request) {
        Some(answer) => answer,
        None => pipe::answer(&open_saved()?, request),
    };
    answer.map_err(|error| QueryMistake { query: request.query.clone(), error }.into())
}

pub fn search<W: Write>(show: &mut Show<W>, options: &Options, query: String, sort: SortKey, is_descending: bool) -> Result<()> {
    let request = Request { query, order: Order { by: sort.into(), is_descending }, limit: options.limit() };
    let answer = ask(&request)?;
    show.found(&request.query, &answer)?;
    for (drive, _) in answer.drives.iter().filter(|(_, health)| *health == Health::Outdated) {
        anstream::eprintln!("Results on {drive} may be out of date, because too much changed while blood-tree was not running. An open window reads the drive again by itself. Without one, run bt index.");
    }
    Ok(())
}

/// Counts everything, which also tells how the drives are doing.
fn everything() -> Request {
    Request { query: String::new(), order: Order::default(), limit: 0 }
}

pub fn status<W: Write>(show: &mut Show<W>) -> Result<()> {
    Ok(show.index_state(&ask(&everything())?)?)
}

pub fn index<W: Write>(show: &mut Show<W>, drives: Vec<String>, without: Vec<String>, no_admin: bool) -> Result<()> {
    if pipe::is_running() {
        bail!("The blood-tree window is using the index. Press F5 there, or quit it from the tray first");
    }
    let drives = if drives.is_empty() { index::followed_drives() } else { drives.iter().map(|d| d.trim_end_matches('\\').to_uppercase()).collect() };
    if drives.is_empty() {
        bail!("No built-in NTFS drive has a change journal, so there is nothing to follow");
    }
    let excluded = if without.is_empty() { Excluded::of_this_user() } else { Excluded { folders: without, system: true, hidden: false } };
    let bar = spinner(format!("Waiting for administrator rights to read {}", drives.join(" and ")));
    let live = index::create(&file()?, &drives, &excluded, no_admin, |p| {
        bar.set_message(format!("Reading {}: {} files", drives.join(" and "), HumanCount(p.files)));
        true
    })?;
    drop(bar);
    live.catch_up_once();
    if pipe::is_running() {
        bail!("A blood-tree window opened in the meantime and uses its own index, so this one was not saved");
    }
    live.save()?;
    show.index_state(&pipe::answer(&live, &everything())?)?;
    if !excluded.folders.is_empty() {
        anstream::eprintln!("Left out: {}", excluded.folders.join(", "));
    }
    Ok(())
}
