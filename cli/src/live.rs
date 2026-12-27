//! Asks the live index: the one of the running window, or else the one it saved. Only Windows has a window that keeps one.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
#[cfg(windows)]
use blood_tree_engine::index::{Live, pipe};
use blood_tree_engine::index::{self, Answer, Excluded, Health, Order, Request};
use indicatif::HumanCount;

use crate::QueryMistake;
use crate::args::{Options, SortKey};
use crate::show::Show;
use crate::source::spinner;

/// Runs instead of everything else in the process that [`index`] starts as an administrator.
#[cfg(windows)]
pub fn help_scanning() -> Option<std::process::ExitCode> {
    use std::ffi::OsStr;
    use std::process::ExitCode;

    let args: Vec<_> = std::env::args_os().collect();
    let [_, flag, pipe] = args.as_slice() else { return None };
    if flag != OsStr::new(pipe::HELPER_FLAG) {
        return None;
    }
    let done = pipe.to_str().is_some_and(|pipe| pipe::run_helper(pipe).is_ok());
    Some(if done { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn file() -> Result<PathBuf> {
    index::default_file().ok_or_else(|| anyhow!("{} is not set, so there is no place for the index", if cfg!(windows) { "LOCALAPPDATA" } else { "HOME" }))
}

fn saved_file() -> Result<PathBuf> {
    let file = file()?;
    if !file.exists() {
        bail!("No live index exists yet. Run bt index to build it");
    }
    Ok(file)
}

fn cannot_be_used(file: &std::path::Path) -> String {
    format!("{} cannot be used, so run bt index to build it again", file.display())
}

#[cfg(windows)]
fn ask(request: &Request) -> Result<Answer> {
    let answer = match pipe::ask(request) {
        Some(answer) => answer,
        None => {
            let file = saved_file()?;
            let live = Live::open(&file).with_context(|| cannot_be_used(&file))?;
            live.catch_up_once();
            pipe::answer(&live, request)
        }
    };
    answer.map_err(|error| QueryMistake { query: request.query.clone(), error }.into())
}

/// Nothing tells what happened since the index was saved, and reading a whole disk again takes too long for a search.
#[cfg(not(windows))]
fn ask(request: &Request) -> Result<Answer> {
    let file = saved_file()?;
    let saved = std::fs::File::open(&file)?;
    let age = saved.metadata()?.modified()?.elapsed().unwrap_or_default();
    let (index, _) = index::Index::load(saved).with_context(|| cannot_be_used(&file))?;
    let answer = index.answer(request, &vec![Health::Saved; index.volumes.len()]).map_err(|error| QueryMistake { query: request.query.clone(), error })?;
    if age.as_secs() >= 60 {
        anstream::eprintln!("The index is from {} ago. Run bt index to read the disk again.", indicatif::HumanDuration(age));
    }
    Ok(answer)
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

/// `C:` for `c:\`. Elsewhere any folder can be listed as if it were a drive.
fn volume_name(drive: String) -> Result<String> {
    if cfg!(windows) {
        return Ok(drive.trim_end_matches('\\').to_uppercase());
    }
    let path = std::fs::canonicalize(&drive).with_context(|| format!("could not open {drive}"))?;
    let path = path.to_str().with_context(|| format!("{drive} is not a valid Unicode path"))?;
    Ok(path.trim_end_matches('/').to_owned())
}

pub fn index<W: Write>(show: &mut Show<W>, drives: Vec<String>, without: Vec<String>, no_admin: bool) -> Result<()> {
    #[cfg(windows)]
    if pipe::is_running() {
        bail!("The blood-tree window is using the index. Press F5 there, or quit it from the tray first");
    }
    let mut drives = if drives.is_empty() { index::followed_drives() } else { drives.into_iter().map(volume_name).collect::<Result<Vec<_>>>()? };
    let mut seen = std::collections::HashSet::new();
    drives.retain(|drive| seen.insert(drive.clone()));
    if drives.is_empty() {
        bail!("No built-in drive can be read, so there is nothing to follow");
    }
    let excluded = if without.is_empty() { Excluded::of_this_user() } else { Excluded { folders: without, system: true, hidden: false } };
    let names = drives.iter().map(|drive| if drive.is_empty() { "/" } else { drive }).collect::<Vec<_>>().join(" and ");
    let bar = spinner(if cfg!(windows) { format!("Waiting for administrator rights to read {names}") } else { format!("Reading {names}") });
    let file = file()?;
    let index = index::read_drives(&file, &drives, &excluded, no_admin, |p| {
        bar.set_message(format!("Reading {names}: {} files", HumanCount(p.files)));
        true
    })?;
    drop(bar);
    #[cfg(windows)]
    {
        let live = Live::new(index, excluded.clone(), file);
        live.catch_up_once();
        if pipe::is_running() {
            bail!("A blood-tree window opened in the meantime and uses its own index, so this one was not saved");
        }
        live.save()?;
        show.index_state(&pipe::answer(&live, &everything())?)?;
    }
    #[cfg(not(windows))]
    {
        index.save_as(&excluded, &file)?;
        show.index_state(&index.answer(&everything(), &vec![Health::Saved; index.volumes.len()])?)?;
    }
    if !excluded.folders.is_empty() {
        anstream::eprintln!("Left out: {}", excluded.folders.join(", "));
    }
    Ok(())
}
