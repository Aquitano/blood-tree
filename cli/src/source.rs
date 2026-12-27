//! Gets a report from a folder, a snapshot or a CSV, and writes files.

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use blood_tree_engine::report::Report;
use blood_tree_engine::scan::{Method, ScanError, ScanOptions, Tree};
use blood_tree_engine::saved;
use blood_tree_engine::snapshot::Snapshot;
use indicatif::{HumanCount, ProgressBar, ProgressFinish, ProgressStyle};
use jiff::Timestamp;

use crate::args::{Options, Output};

/// What `path` or `--from` points at.
pub fn open(path: Option<&Path>, options: &Options) -> Result<Report> {
    let Some(file) = &options.from else {
        return scan(path.unwrap_or(Path::new(".")), options);
    };
    let tree = load(file)?.tree;
    let Some(path) = path else { return Ok(Report::new(tree)) };
    let folder = tree
        .find_path(path)
        .filter(|&id| tree.is_dir(id))
        .ok_or_else(|| anyhow!("{0} does not contain folder {1}. Run bt --from {0} to list its contents", file.display(), path.display()))?;
    let subtree = tree.subtree(folder).map_err(|_| anyhow!("could not open folder {} from {}", path.display(), file.display()))?;
    Ok(Report::new(subtree))
}

/// Reads a snapshot, a CSV or, for a folder, the disk.
pub fn load_or_scan(path: &Path, options: &Options) -> Result<Snapshot> {
    if path.is_dir() {
        return Ok(Snapshot { tree: scan(path, options)?.tree, saved: Timestamp::now() });
    }
    load(path)
}

pub fn load(file: &Path) -> Result<Snapshot> {
    let _spinner = spinner(format!("Reading {}", file.display()));
    saved::open(file).with_context(|| file.display().to_string())
}

fn scan(path: &Path, options: &Options) -> Result<Report> {
    let spinner = spinner(format!("Scanning {}", path.display()));
    let scan_options = ScanOptions { threads: options.threads, exclude: options.exclude.clone(), ..ScanOptions::default() };
    let started = Instant::now();
    let report = Report::scan_with(path, &scan_options, |p| {
        spinner.set_message(format!(
            "Scanning {}: {} files, {} on disk",
            path.display(),
            HumanCount(p.files),
            humansize::format_size(p.allocated, humansize::WINDOWS)
        ));
        true
    });
    drop(spinner);
    let is_slow_drive = cfg!(windows) && path.parent().is_none() && started.elapsed() > Duration::from_secs(10);
    if is_slow_drive && report.as_ref().is_ok_and(|r| r.tree.method() == Method::Walk) {
        anstream::eprintln!("A terminal with administrator rights can scan a whole NTFS drive much faster.");
    }
    report.map_err(|error| match error {
        ScanError::Unreadable(_) if !path.exists() => anyhow!("{} does not exist", path.display()),
        ScanError::Unreadable(_) if path.is_file() => anyhow!("{} is a file. Use --from to read a snapshot or CSV", path.display()),
        ScanError::Unreadable(_) => anyhow!("{error}. Your account may not have access. Try a terminal with administrator rights"),
        error => anyhow!("{error}"),
    })
}

/// Shows itself only when standard error is a terminal, and disappears when dropped.
pub fn spinner(message: String) -> ProgressBar {
    let spinner = ProgressBar::new_spinner().with_message(message).with_finish(ProgressFinish::AndClear);
    if let Ok(style) = ProgressStyle::with_template("{spinner} {wide_msg}") {
        spinner.set_style(style);
    }
    spinner.enable_steady_tick(Duration::from_millis(100));
    spinner
}

/// Creates the file, writes it, and removes it again when writing fails.
pub fn write_file(path: &Path, force: bool, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<()> {
    let opened = if force { File::create(path) } else { File::create_new(path) };
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            bail!("{} already exists. Use --force to replace it or -o to choose another name", path.display())
        }
        Err(e) => return Err(e).with_context(|| format!("could not create {}", path.display())),
    };
    let mut out = BufWriter::with_capacity(1 << 20, file);
    let written = write(&mut out).and_then(|()| out.flush());
    drop(out);
    if written.is_err() && !force {
        let _ = std::fs::remove_file(path);
    }
    written.with_context(|| format!("could not write {}", path.display()))
}

/// `Users-2026-12-24.btsnap` in the current folder, unless `-o` says otherwise.
pub fn snapshot_path(output: &Output, tree: &Tree) -> PathBuf {
    output.output.clone().unwrap_or_else(|| PathBuf::from(format!("{}.btsnap", saved::file_stem(tree))))
}
