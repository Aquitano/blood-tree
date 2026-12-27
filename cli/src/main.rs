//! `bt`: blood-tree on the command line. It has no command that deletes anything.

mod args;
#[cfg(windows)]
mod live;
mod show;
mod source;

use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

use anyhow::{Context, Result};
use blood_tree_engine::query::{Query, QueryError};
use blood_tree_engine::report::Report;
use blood_tree_engine::scan::Tree;
use blood_tree_engine::{snapshot, volumes};
use clap::Parser;
#[cfg(windows)]
use clap::{CommandFactory, error::ErrorKind};
use jiff::Timestamp;

use args::{Cli, Command, Output};
use show::Show;

const WRONG_USAGE: u8 = 2;

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(code) = live::help_scanning() {
        return code;
    }
    let cli = Cli::parse();
    #[cfg(windows)]
    if matches!(cli.command, Some(Command::Search { .. } | Command::Index { .. })) && (cli.options.from.is_some() || !cli.options.exclude.is_empty()) {
        let message = "--from and --exclude are for scans, and the live index is not one. Use bt index --without to leave out folders";
        Cli::command().error(ErrorKind::ArgumentConflict, message).exit();
    }
    // Building the pool fails only when it already exists, and nothing has used it yet.
    let _ = rayon::ThreadPoolBuilder::new().num_threads(cli.options.threads).build_global();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if is_broken_pipe(&error) => ExitCode::SUCCESS,
        Err(error) => {
            anstream::eprintln!("bt: {error:#}");
            if error.is::<QueryMistake>() { ExitCode::from(WRONG_USAGE) } else { ExitCode::FAILURE }
        }
    }
}

/// Whether the reader of a pipe, such as `head`, has seen enough.
fn is_broken_pipe(error: &anyhow::Error) -> bool {
    let kind = |cause: &(dyn std::error::Error + 'static)| {
        let from_json = cause.downcast_ref::<serde_json::Error>().and_then(serde_json::Error::io_error_kind);
        cause.downcast_ref::<io::Error>().map(io::Error::kind).or(from_json)
    };
    error.chain().any(|cause| kind(cause) == Some(io::ErrorKind::BrokenPipe))
}

#[derive(Debug)]
struct QueryMistake {
    query: String,
    error: QueryError,
}

impl std::error::Error for QueryMistake {}

impl std::fmt::Display for QueryMistake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let before = self.query[..self.error.range.start].chars().count();
        let wrong = self.query[self.error.range.clone()].chars().count().max(1);
        write!(f, "{}\n  {}\n  {}{}", self.error, self.query, " ".repeat(before), "^".repeat(wrong))
    }
}

fn run(cli: Cli) -> Result<()> {
    let options = &cli.options;
    let open = |path: Option<&Path>| source::open(path, options);
    let mut show = Show::new(BufWriter::new(anstream::stdout().lock()), options);
    match cli.command {
        None => show.summary(&open(cli.path.as_deref())?)?,
        Some(Command::Top { path }) => show.top(&open(path.as_deref())?)?,
        Some(Command::Tree { path, depth }) => show.tree(&open(path.as_deref())?, depth)?,
        Some(Command::Find { query, path }) => {
            let parsed = Query::parse(&query, SystemTime::now()).map_err(|error| QueryMistake { query: query.clone(), error })?;
            show.find(&open(path.as_deref())?, &query, &parsed)?;
        }
        #[cfg(windows)]
        Some(Command::Search { query, sort, descending }) => live::search(&mut show, options, query, sort, descending)?,
        #[cfg(windows)]
        Some(Command::Index { status: true, .. }) => live::status(&mut show)?,
        #[cfg(windows)]
        Some(Command::Index { drives, without, no_admin, .. }) => live::index(&mut show, drives, without, no_admin)?,
        Some(Command::Types { path }) => show.types(&open(path.as_deref())?)?,
        Some(Command::Dupes { path, by, min_size }) => {
            let report = open(path.as_deref())?;
            let bar = source::spinner("Comparing files".to_owned());
            let groups = report.duplicates(by.into(), min_size, |p| {
                bar.set_message(format!("Comparing files: read {} of {}", show::human(p.bytes_read), show::human(p.bytes_total)));
                true
            });
            drop(bar);
            show.dupes(&report, &groups, by, min_size)?;
        }
        Some(Command::Clean { path }) => show.clean(&open(path.as_deref())?)?,
        Some(Command::Export { path, csv: _, output }) => {
            let report = open(path.as_deref())?;
            let write = |out: &mut dyn Write| if options.json { report.write_json(out) } else { report.write_csv(out) };
            match &output.output {
                Some(file) => {
                    source::write_file(file, output.force, write)?;
                    anstream::eprintln!("Wrote {}", file.display());
                }
                None => write(&mut io::stdout().lock()).context("could not write the export")?,
            }
        }
        Some(Command::Import { csv, output }) => {
            let loaded = source::load(&csv)?;
            save(&mut show, loaded.tree, loaded.saved, &output)?;
        },
        Some(Command::Snapshot { path, output }) => save(&mut show, open(path.as_deref())?.tree, Timestamp::now(), &output)?,
        Some(Command::Diff { old, new }) => {
            let before = source::load_or_scan(&old, options)?;
            let after = source::load_or_scan(&new, options)?;
            show.diff(&before, &after, &snapshot::compare(&before.tree, &after.tree))?;
        }
        Some(Command::Volumes) => show.volumes(&volumes::volumes())?,
    }
    show.finish()?;
    Ok(())
}

fn save<W: Write>(show: &mut Show<W>, tree: Tree, saved: Timestamp, output: &Output) -> Result<()> {
    let file = source::snapshot_path(output, &tree);
    source::write_file(&file, output.force, |out| snapshot::save(&tree, saved, out))?;
    show.saved(&Report::new(tree), &file)?;
    Ok(())
}
