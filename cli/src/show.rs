//! Prints results as text or as the JSON that `cli/README.md` documents.

use std::borrow::Cow;
use std::io::{self, Write};
use std::path::Path;

use blood_tree_engine::duplicates::DuplicateGroup;
use blood_tree_engine::export::Item;
use blood_tree_engine::query::Query;
use blood_tree_engine::report::Report;
use blood_tree_engine::scan::{NodeId, ROOT};
use blood_tree_engine::snapshot::Change;
use blood_tree_engine::volumes::Volume;
use indicatif::HumanCount;
use owo_colors::OwoColorize;
use serde::Serialize;
use serde_json::{Value, json};

use crate::args::{By, Options};
use blood_tree_engine::snapshot::Snapshot;

const BAR_WIDTH: usize = 20;
const TYPES_IN_SUMMARY: usize = 8;
/// Paths listed under each duplicate group or suggestion in text output.
const PATHS_PER_GROUP: usize = 5;

pub fn human(bytes: u64) -> String {
    humansize::format_size(bytes, humansize::WINDOWS.decimal_places(1))
}

pub struct Show<'a, W: Write> {
    out: W,
    options: &'a Options,
}

/// An item with its share of the folder that holds it.
#[derive(Serialize)]
struct Child {
    #[serde(flatten)]
    item: Item,
    share: f32,
}

#[derive(Serialize)]
struct Branch {
    #[serde(flatten)]
    item: Item,
    share: f32,
    children: Vec<Branch>,
    /// Children left out because of `--limit`.
    omitted: usize,
}

impl<'a, W: Write> Show<'a, W> {
    pub fn new(out: W, options: &'a Options) -> Show<'a, W> {
        Show { out, options }
    }

    pub fn finish(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    fn json(&mut self, value: &Value) -> io::Result<()> {
        writeln!(self.out, "{value:#}")
    }

    fn size(&self, bytes: u64) -> String {
        if self.options.bytes { bytes.to_string() } else { human(bytes) }
    }

    fn share_of(&self, report: &Report) -> impl Fn(u64) -> f64 + use<W> {
        let total = report.tree.allocated(ROOT).max(1) as f64;
        move |bytes| bytes as f64 / total
    }

    fn heading(&mut self, report: &Report) -> io::Result<()> {
        let root = report.tree.info(ROOT);
        writeln!(
            self.out,
            "{}\n{} on disk, {} in {} and {}\n",
            plain(report.tree.name(ROOT)).bold(),
            self.size(root.allocated).bold(),
            self.size(root.size),
            count(root.files.into(), "file"),
            count(root.dirs.into(), "folder"),
        )
    }

    fn footer(&mut self, report: &Report) -> io::Result<()> {
        if report.unreadable > 0 {
            writeln!(
                self.out,
                "\n{} could not be read, so what is inside is missing here. An administrator can read most folders.",
                count(report.unreadable as u64, "folder")
            )?;
        }
        Ok(())
    }

    fn bar_line(&mut self, bytes: u64, share: f64, label: &str) -> io::Result<()> {
        let filled = ((share * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
        writeln!(
            self.out,
            "{:>11} {:>4.0}% {}{} {label}",
            self.size(bytes),
            share * 100.0,
            "█".repeat(filled).cyan(),
            "░".repeat(BAR_WIDTH - filled).dimmed()
        )
    }

    fn omitted(&mut self, count: usize, what: &str) -> io::Result<()> {
        if count > 0 {
            writeln!(self.out, "{}", format!("{:>11} more {what}, use -n 0 to see all", HumanCount(count as u64)).dimmed())?;
        }
        Ok(())
    }

    pub fn summary(&mut self, report: &Report) -> io::Result<()> {
        let children = report.children_by_size(ROOT);
        let shown = &children[..children.len().min(self.options.limit())];
        let types = &report.types[..report.types.len().min(TYPES_IN_SUMMARY)];
        if self.options.json {
            let children: Vec<Child> = shown.iter().map(|&id| Child { item: report.item(id), share: report.share(id) }).collect();
            return self.json(&json!({
                "scan": scan(report),
                "children": children,
                "children_omitted": report.children_by_size(ROOT).len() - shown.len(),
                "types": types.iter().map(type_row).collect::<Vec<_>>(),
            }));
        }
        self.heading(report)?;
        for &id in shown {
            self.bar_line(report.tree.counted(id), report.share(id).into(), &label(report, id))?;
        }
        self.omitted(children.len() - shown.len(), "items")?;
        writeln!(self.out, "\n{}", "Largest file types".bold())?;
        self.type_lines(report, types.len())?;
        self.footer(report)
    }

    fn type_lines(&mut self, report: &Report, limit: usize) -> io::Result<()> {
        let share = self.share_of(report);
        for t in &report.types[..report.types.len().min(limit)] {
            let name = if t.extension.is_empty() { "no extension".to_owned() } else { format!(".{}", plain(&t.extension)) };
            self.bar_line(t.bytes, share(t.bytes), &format!("{name:<14} {:<10} {}", t.kind.label().dimmed(), count(t.files, "file")))?;
        }
        Ok(())
    }

    pub fn types(&mut self, report: &Report) -> io::Result<()> {
        let shown = report.types.len().min(self.options.limit());
        if self.options.json {
            let types: Vec<_> = report.types[..shown].iter().map(type_row).collect();
            return self.json(&json!({ "scan": scan(report), "total": report.types.len(), "types": types }));
        }
        self.heading(report)?;
        self.type_lines(report, shown)?;
        self.omitted(report.types.len() - shown, "types")?;
        self.footer(report)
    }

    pub fn top(&mut self, report: &Report) -> io::Result<()> {
        // `largest` stops at a fixed length, and a search does not.
        let files = Query::parse("=file", std::time::SystemTime::now()).map(|q| report.search(&q, self.options.limit())).unwrap_or_default();
        if self.options.json {
            let items: Vec<Item> = files.ids.iter().map(|&id| report.item(id)).collect();
            return self.json(&json!({ "scan": scan(report), "total": files.total, "items": items }));
        }
        self.heading(report)?;
        for &id in &files.ids {
            self.item_line(report, id)?;
        }
        self.footer(report)
    }

    fn item_line(&mut self, report: &Report, id: NodeId) -> io::Result<()> {
        let item = report.item(id);
        let date = item.modified.map_or_else(String::new, |t| t.to_zoned(jiff::tz::TimeZone::system()).date().to_string());
        let path = if report.tree.is_dir(id) { with_separator(&item.path, report.tree.separator()) } else { item.path };
        writeln!(self.out, "{:>11}  {:<10}  {}", self.size(item.allocated), date.dimmed(), plain(&path))
    }

    pub fn find(&mut self, report: &Report, query: &str, parsed: &Query) -> io::Result<()> {
        let matches = report.search(parsed, self.options.limit());
        if self.options.json {
            let items: Vec<Item> = matches.ids.iter().map(|&id| report.item(id)).collect();
            return self.json(&json!({
                "scan": scan(report),
                "query": query,
                "total": matches.total,
                "allocated": matches.bytes,
                "items": items,
            }));
        }
        if matches.total == 0 {
            return writeln!(self.out, "Nothing in {} matches {query}", plain(report.tree.name(ROOT)));
        }
        for &id in &matches.ids {
            self.item_line(report, id)?;
        }
        self.omitted(matches.total - matches.ids.len(), "matches")?;
        writeln!(self.out, "\n{} using {} on disk", count(matches.total as u64, "match"), self.size(matches.bytes).bold())
    }

    #[cfg(windows)]
    pub fn found(&mut self, query: &str, answer: &blood_tree_engine::index::pipe::Answer) -> io::Result<()> {
        use blood_tree_engine::export::{ItemType, flag_names};
        use blood_tree_engine::scan::Flags;

        let modified = |seconds: u32| jiff::Timestamp::from_second(seconds.into()).ok().filter(|_| seconds != 0);
        if self.options.json {
            let kind = |flags: Flags| match (flags.has(Flags::LINK), flags.has(Flags::DIR)) {
                (true, _) => ItemType::Link,
                (_, true) => ItemType::Folder,
                _ => ItemType::File,
            };
            let item = |row: &blood_tree_engine::index::pipe::Row| {
                json!({ "path": row.path, "type": kind(row.flags()), "size": row.size, "modified": modified(row.modified), "flags": flag_names(row.flags()) })
            };
            let items: Vec<Value> = answer.rows.iter().map(item).collect();
            return self.json(&json!({ "query": query, "total": answer.total, "items": items, "drives": drives(answer) }));
        }
        if answer.total == 0 {
            writeln!(self.out, "Nothing matches {query}")?;
        }
        for row in &answer.rows {
            let date = modified(row.modified).map_or_else(String::new, |t| t.to_zoned(jiff::tz::TimeZone::system()).date().to_string());
            let path = if row.flags().has(Flags::DIR) { with_separator(&row.path, "\\") } else { row.path.clone() };
            writeln!(self.out, "{:>11}  {:<10}  {}", self.size(row.size), date.dimmed(), plain(&path))?;
        }
        self.omitted(answer.total - answer.rows.len(), "matches")?;
        if answer.total > 0 {
            writeln!(self.out, "\n{} in {:.1} ms", count(answer.total as u64, "match"), answer.took)?;
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn index_state(&mut self, answer: &blood_tree_engine::index::pipe::Answer) -> io::Result<()> {
        if self.options.json {
            return self.json(&json!({ "items": answer.total, "drives": drives(answer) }));
        }
        writeln!(self.out, "{} in the live index", count(answer.total as u64, "item"))?;
        for (drive, health) in &answer.drives {
            writeln!(self.out, "{drive}  {}", serde_json::to_string(health)?.trim_matches('"'))?;
        }
        Ok(())
    }

    pub fn tree(&mut self, report: &Report, depth: usize) -> io::Result<()> {
        if self.options.json {
            let tree = self.branch(report, ROOT, depth);
            return self.json(&json!({ "scan": scan(report), "tree": tree }));
        }
        self.heading(report)?;
        self.tree_level(report, ROOT, depth, 0)?;
        self.footer(report)
    }

    fn branch(&self, report: &Report, id: NodeId, depth: usize) -> Branch {
        let all = report.children_by_size(id);
        let shown = if depth == 0 { &[] } else { &all[..all.len().min(self.options.limit())] };
        Branch {
            item: report.item(id),
            share: if id == ROOT { 1.0 } else { report.share(id) },
            children: shown.iter().map(|&child| self.branch(report, child, depth - 1)).collect(),
            omitted: all.len() - shown.len(),
        }
    }

    fn tree_level(&mut self, report: &Report, id: NodeId, depth: usize, indent: usize) -> io::Result<()> {
        if depth == 0 {
            return Ok(());
        }
        let children = report.children_by_size(id);
        let shown = children.len().min(self.options.limit());
        for &child in &children[..shown] {
            let share = report.share(child) * 100.0;
            let bytes = self.size(report.tree.counted(child));
            writeln!(self.out, "{bytes:>11} {share:>4.0}%  {}{}", "  ".repeat(indent), label(report, child))?;
            self.tree_level(report, child, depth - 1, indent + 1)?;
        }
        if shown < children.len() {
            let line = format!("{:>18}{}and {} more", "", "  ".repeat(indent), HumanCount((children.len() - shown) as u64));
            writeln!(self.out, "{}", line.dimmed())?;
        }
        Ok(())
    }

    pub fn dupes(&mut self, report: &Report, groups: &[DuplicateGroup], by: By, min_size: u64) -> io::Result<()> {
        let wasted: u64 = groups.iter().map(DuplicateGroup::wasted).sum();
        let shown = &groups[..groups.len().min(self.options.limit())];
        if self.options.json {
            let by = match by {
                By::Content => "content",
                By::Name => "name",
                By::NameDate => "name-date",
            };
            let groups_json: Vec<_> = shown
                .iter()
                .map(|g| json!({ "size": g.size, "wasted": g.wasted(), "paths": paths(report, &g.ids) }))
                .collect();
            return self.json(&json!({
                "scan": scan(report),
                "by": by,
                "min_size": min_size,
                "total": groups.len(),
                "wasted": wasted,
                "groups": groups_json,
            }));
        }
        if groups.is_empty() {
            return writeln!(self.out, "No duplicates of at least {}", self.size(min_size));
        }
        for group in shown {
            writeln!(self.out, "{} wasted by {} of {}", self.size(group.wasted()).bold(), count(group.ids.len() as u64, "file"), self.size(group.size))?;
            self.path_lines(report, &group.ids)?;
        }
        self.omitted(groups.len() - shown.len(), "groups")?;
        writeln!(self.out, "\n{} wasting {}", count(groups.len() as u64, "group"), self.size(wasted).bold())?;
        if !matches!(by, By::Content) {
            writeln!(self.out, "Only names and sizes were compared. Use --by content to be sure the files are the same.")?;
        }
        Ok(())
    }

    fn path_lines(&mut self, report: &Report, ids: &[NodeId]) -> io::Result<()> {
        let shown = if self.options.limit == 0 { ids.len() } else { ids.len().min(PATHS_PER_GROUP) };
        for &id in &ids[..shown] {
            writeln!(self.out, "{:>11}  {}", self.size(report.tree.counted(id)), plain(&report.tree.path(id).to_string_lossy()))?;
        }
        self.omitted(ids.len() - shown, "paths")
    }

    pub fn clean(&mut self, report: &Report) -> io::Result<()> {
        let suggestions = report.suggestions();
        if self.options.json {
            let limit = self.options.limit();
            let rows: Vec<_> = suggestions
                .iter()
                .map(|s| {
                    json!({
                        "title": s.title,
                        "detail": s.detail,
                        "safety": s.safety,
                        "allocated": s.bytes,
                        "total": s.ids.len(),
                        "paths": paths(report, &s.ids[..s.ids.len().min(limit)]),
                        "keep": paths(report, &s.keep),
                    })
                })
                .collect();
            return self.json(&json!({ "scan": scan(report), "suggestions": rows }));
        }
        if suggestions.is_empty() {
            return writeln!(self.out, "Found nothing in {} that is known to be left over", plain(report.tree.name(ROOT)));
        }
        for s in &suggestions {
            let safety = serde_json::to_string(&s.safety)?;
            let safety = if s.ids.is_empty() { "information only" } else { safety.trim_matches('"') };
            writeln!(self.out, "{} {} ({safety})\n  {}", self.size(s.bytes).bold(), s.title.bold(), plain(&s.detail))?;
            self.path_lines(report, if s.ids.is_empty() { &s.keep } else { &s.ids })?;
            writeln!(self.out)?;
        }
        writeln!(self.out, "bt only lists these. Nothing was deleted.")
    }

    pub fn diff(&mut self, before: &Snapshot, after: &Snapshot, changes: &[Change]) -> io::Result<()> {
        let shown = &changes[..changes.len().min(self.options.limit())];
        let (was, is) = (before.tree.allocated(ROOT), after.tree.allocated(ROOT));
        if self.options.json {
            let side = |s: &Snapshot| json!({ "root": s.tree.name(ROOT), "saved": s.saved, "allocated": s.tree.allocated(ROOT) });
            let rows: Vec<_> = shown
                .iter()
                .map(|c| {
                    json!({
                        "path": c.path.to_string_lossy(),
                        "type": if c.is_dir { "folder" } else { "file" },
                        "kind": c.kind,
                        "before": c.before,
                        "after": c.after,
                        "change": c.delta(),
                    })
                })
                .collect();
            return self.json(&json!({
                "before": side(before),
                "after": side(after),
                "change": is as i64 - was as i64,
                "total": changes.len(),
                "changes": rows,
            }));
        }
        let when = |s: &Snapshot| s.saved.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string();
        writeln!(
            self.out,
            "{}: {} on {}, {} on {} ({})\n",
            plain(after.tree.name(ROOT)).bold(),
            self.size(was),
            when(before),
            self.size(is),
            when(after),
            self.signed(is as i64 - was as i64).bold()
        )?;
        if before.tree.name(ROOT) != after.tree.name(ROOT) {
            writeln!(self.out, "These are different folders: the older scan is of {}\n", plain(before.tree.name(ROOT)))?;
        }
        for c in shown {
            let kind = serde_json::to_string(&c.kind)?;
            let path = c.path.to_string_lossy();
            let path = if c.is_dir { with_separator(&path, after.tree.separator()) } else { path.into_owned() };
            writeln!(self.out, "{:>12}  {:<8} {}", self.signed(c.delta()), kind.trim_matches('"').dimmed(), plain(&path))?;
        }
        self.omitted(changes.len() - shown.len(), "changes")
    }

    fn signed(&self, change: i64) -> String {
        format!("{}{}", if change < 0 { "-" } else { "+" }, self.size(change.unsigned_abs()))
    }

    pub fn volumes(&mut self, volumes: &[Volume]) -> io::Result<()> {
        let kind = |v: &Volume| format!("{:?}", v.kind).to_lowercase();
        if self.options.json {
            let rows: Vec<_> = volumes
                .iter()
                .map(|v| {
                    json!({
                        "root": v.root.to_string_lossy(),
                        "label": v.label,
                        "file_system": v.file_system,
                        "kind": kind(v),
                        "total": v.total,
                        "free": v.free,
                    })
                })
                .collect();
            return self.json(&json!({ "volumes": rows }));
        }
        for v in volumes {
            let used = v.total.saturating_sub(v.free);
            let label = format!("{} {} ({}, {}), {} free", v.root.display().bold(), plain(&v.label), v.file_system, kind(v), self.size(v.free));
            self.bar_line(used, used as f64 / v.total.max(1) as f64, &label)?;
        }
        Ok(())
    }

    pub fn saved(&mut self, report: &Report, file: &Path) -> io::Result<()> {
        if self.options.json {
            return self.json(&json!({ "scan": scan(report), "saved": file.to_string_lossy() }));
        }
        let name = file.display();
        writeln!(self.out, "Saved {} to {name}\nAsk it something with bt find \"larger:1g\" --from \"{name}\"", count(report.tree.files(ROOT).into(), "file"))
    }
}

/// `1 file`, `1,200 files`
fn count(number: u64, noun: &str) -> String {
    let ending = match (number, noun.ends_with("ch")) {
        (1, _) => "",
        (_, true) => "es",
        _ => "s",
    };
    format!("{} {noun}{ending}", HumanCount(number))
}

#[cfg(windows)]
fn drives(answer: &blood_tree_engine::index::pipe::Answer) -> Vec<Value> {
    answer.drives.iter().map(|(drive, health)| json!({ "drive": drive, "state": health })).collect()
}

fn scan(report: &Report) -> Value {
    let root = report.tree.info(ROOT);
    json!({
        "root": report.tree.name(ROOT),
        "size": root.size,
        "allocated": root.allocated,
        "files": root.files,
        "folders": root.dirs,
        "unreadable": report.unreadable,
    })
}

fn type_row(t: &blood_tree_engine::report::TypeTotal) -> Value {
    json!({ "extension": t.extension, "kind": t.kind, "allocated": t.bytes, "files": t.files })
}

fn paths(report: &Report, ids: &[NodeId]) -> Vec<String> {
    ids.iter().map(|&id| report.tree.path(id).to_string_lossy().into_owned()).collect()
}

fn with_separator(path: &str, separator: &str) -> String {
    if path.ends_with(separator) { path.to_owned() } else { format!("{path}{separator}") }
}

fn label(report: &Report, id: NodeId) -> String {
    let name = report.tree.name(id);
    let name = if report.tree.is_dir(id) { plain(&with_separator(name, report.tree.separator())).blue().to_string() } else { plain(name).into_owned() };
    match (report.tree.is_link(id), report.tree.is_hard_link(id), report.tree.is_unreadable(id)) {
        (true, ..) => format!("{name} {}", "link".dimmed()),
        (_, true, _) => format!("{name} {}", "hard link".dimmed()),
        (.., true) => format!("{name} {}", "no access".yellow()),
        _ => name,
    }
}

/// Names on some systems may hold line breaks and terminal codes, so those are spelled out.
fn plain(name: &str) -> Cow<'_, str> {
    if !name.contains(char::is_control) {
        return Cow::Borrowed(name);
    }
    name.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect::<String>().into()
}
