//! Suggests what people usually can delete. Nothing here deletes anything.
//!
//! A name alone is never enough: every rule also looks for files that only the program behind the
//! folder writes, and nothing inside an installed program or the system is ever suggested.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use crate::report::{Report, id_runs};
use crate::scan::{NodeId, ROOT, Tree, display_path};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Safety {
    /// Nothing will miss it.
    Safe,
    /// A program downloads or builds it again when it is needed.
    Rebuildable,
    /// Only the owner can tell.
    Review,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Suggestion {
    /// What to delete. Empty when the suggestion is only information.
    pub ids: Vec<NodeId>,
    /// Items to show that must not be deleted by hand.
    pub keep: Vec<NodeId>,
    pub title: String,
    pub detail: String,
    pub safety: Safety,
    pub bytes: u64,
}

const DAY: u64 = 86_400;
const TEMP_IS_OLD_AFTER: u64 = 7 * DAY;
const INSTALLER_IS_OLD_AFTER: u64 = 90 * DAY;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Rule {
    Temp,
    BrowserCache,
    PackageCache,
    PnpmTools,
    GoBuildCache,
    ShaderCache,
    NodeModules,
    CargoTarget,
    UnrealOutput,
    DotNetOutput,
    PythonEnvironment,
    PythonBytecode,
    WebOutput,
    HiddenProjects,
    WindowsUpdate,
    CrashDumps,
    PreviousWindows,
    OldInstallers,
    RecycleBin,
    VirtualDisks,
}

impl Rule {
    fn describe(self) -> (Safety, &'static str, &'static str) {
        use Safety::{Rebuildable, Review, Safe};
        match self {
            Rule::Temp => (Safe, "Old temporary files", "Programs left these in the temp folder and nothing inside has changed for a week. Files that are still open cannot be deleted and stay."),
            Rule::BrowserCache => (Safe, "Browser and app caches", "Copies of pages and images from the web. Close the program first. Sites load a little slower the first time after that; logins and history stay."),
            Rule::PackageCache => (Rebuildable, "Package manager caches", "Packages that npm, bun, pnpm, Yarn, Cargo, pip, uv, NuGet, Gradle, Go, Homebrew or mise downloaded. They are downloaded again when a project needs them, which takes an internet connection."),
            Rule::PnpmTools => (Review, "pnpm store with installed tools", "Tools that pnpm installed run from the links folder in this store, sometimes pnpm itself. They stop working without it until you install them again. To remove only what nothing uses, run pnpm store prune."),
            Rule::GoBuildCache => (Rebuildable, "Go build and lint caches", "What Go and linters such as golangci-lint worked out before. The next build, test or lint starts from zero and takes longer."),
            Rule::ShaderCache => (Safe, "Shader caches", "Shaders and GPU programs that the graphics driver compiled. Close games first. They load slower or stutter the first time after that."),
            Rule::NodeModules => (Rebuildable, "node_modules folders", "Installed JavaScript packages. The project does not run until you install them again, for example with npm install."),
            Rule::CargoTarget => (Rebuildable, "Rust build folders", "What Cargo built. The next build starts from zero and takes longer. Files next to these folders are not included."),
            Rule::UnrealOutput => (Rebuildable, "Unreal build files", "The Intermediate and DerivedDataCache folders of a project. Close the editor first. It compiles the code and shaders again, which can take long in a big project."),
            Rule::DotNetOutput => (Rebuildable, ".NET build folders", "The bin and obj folders next to a project file. The next build creates them again."),
            Rule::PythonEnvironment => (Rebuildable, "Python environments", "Installed Python packages of a project that lists what it needs. Create the environment again before running the project."),
            Rule::PythonBytecode => (Safe, "Python bytecode", "Python writes these files again the next time the code runs."),
            Rule::WebOutput => (Rebuildable, "Web build output", "Built from the source code next to it. The site needs a new build before it can be started or published again."),
            Rule::HiddenProjects => (Review, "Packages and build output in hidden folders", "Tools keep projects in hidden folders, but also their own plugins, which stop working without these files. Check what each one belongs to before you delete it."),
            Rule::WindowsUpdate => (Safe, "Windows Update downloads", "Update files that Windows keeps after installing them. Windows downloads what it still needs again. Deleting them needs administrator rights."),
            Rule::CrashDumps => (Safe, "Crash reports", "Memory contents saved when a program or Windows crashed. They only help to find the cause of that crash."),
            Rule::PreviousWindows => (Review, "Previous Windows installation", "Without it you cannot go back to the version of Windows from before the last upgrade. Look for personal files in its Users folder, then remove it in Settings, System, Storage, Temporary files."),
            Rule::OldInstallers => (Review, "Old installers in Downloads", "Setup files and disk images from more than 90 days ago. Programs that are already installed do not need them, but some may be programs that run without installing."),
            Rule::RecycleBin => (Review, "Recycle bin", "Files you already deleted. After this they cannot be restored."),
            Rule::VirtualDisks => (Review, "Docker and WSL disks", "Do not delete these files: each one holds a whole Linux system or all Docker images and volumes. To make them smaller, run docker system prune, or delete files inside Linux, and then compact the disk."),
        }
    }
}

struct Finding {
    rule: Rule,
    /// The folder or file whose contents no other rule may claim.
    claims: NodeId,
    ids: Vec<NodeId>,
}

impl Report {
    /// Lists what can probably go, most bytes first.
    pub fn suggestions(&self) -> Vec<Suggestion> {
        let tree = &self.tree;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let finder = Finder { tree, root: components(tree.name(ROOT)), now };
        let findings: Vec<Finding> = id_runs(tree)
            .flat_map_iter(|ids| ids.filter(|&id| tree.is_dir(id) && !tree.is_link(id)).filter_map(|id| finder.examine(id)))
            .collect();

        let mut claimed = vec![false; tree.ids().len()];
        findings.iter().for_each(|f| claimed[f.claims as usize] = true);
        let is_nested = |id| std::iter::successors(tree.parent(id), |&up| tree.parent(up)).any(|up| claimed[up as usize]);

        let mut by_rule: BTreeMap<Rule, Vec<NodeId>> = BTreeMap::new();
        for finding in findings.into_iter().filter(|f| !is_nested(f.claims)) {
            by_rule.entry(finding.rule).or_default().extend(finding.ids);
        }
        let unreviewed = by_rule.iter().filter(|(rule, _)| rule.describe().0 != Safety::Review).flat_map(|(_, ids)| ids);
        let linked = linked_from_elsewhere(tree, unreviewed.copied());
        by_rule.values_mut().for_each(|ids| ids.retain(|id| !linked.contains_key(id)));

        let mut suggestions: Vec<Suggestion> = by_rule
            .into_iter()
            .map(|(rule, mut ids)| {
                ids.sort_unstable_by_key(|&id| (std::cmp::Reverse(tree.counted(id)), id));
                let (safety, title, detail) = rule.describe();
                let bytes = ids.iter().map(|&id| tree.counted(id)).sum();
                let (ids, keep) = if rule == Rule::VirtualDisks { (Vec::new(), ids) } else { (ids, Vec::new()) };
                Suggestion { ids, keep, title: title.to_owned(), detail: detail.to_owned(), safety, bytes }
            })
            .collect();
        if let Some(link) = linked.values().min() {
            let mut ids: Vec<NodeId> = linked.keys().copied().collect();
            ids.sort_unstable_by_key(|&id| (std::cmp::Reverse(tree.counted(id)), id));
            suggestions.push(Suggestion {
                bytes: ids.iter().map(|&id| tree.counted(id)).sum(),
                ids,
                keep: Vec::new(),
                title: "Folders in use through links".to_owned(),
                detail: format!("Links elsewhere lead into these, for example {}. Whatever uses such a link stops working without them.", link.display()),
                safety: Safety::Review,
            });
        }
        suggestions.retain(|s| s.bytes > 0);
        suggestions.sort_by_key(|s| std::cmp::Reverse(s.bytes));
        suggestions
    }
}

/// The items that a link outside of them leads into, each with one such link. A scan does not record where
/// links lead, so this asks the disk, and finds nothing for a scan from another computer.
fn linked_from_elsewhere(tree: &Tree, ids: impl Iterator<Item = NodeId>) -> HashMap<NodeId, PathBuf> {
    let key = |path: &Path| path.to_string_lossy().to_lowercase();
    let items: HashMap<String, NodeId> = ids.map(|id| (key(&tree.path(id)), id)).collect();
    if items.is_empty() {
        return HashMap::new();
    }
    let links = id_runs(tree).flat_map_iter(|ids| ids.filter(|&id| tree.is_link(id)));
    links
        .filter_map(|link| {
            let path = tree.path(link);
            let item_around = |target: &Path| target.ancestors().find_map(|at| items.get(&key(at)).copied());
            // The written target still counts when it is gone. The real one sees through other links and short names.
            let written = without_dots(&path.parent()?.join(path.read_link().ok()?));
            let item = item_around(&written).or_else(|| item_around(&display_path(&path.canonicalize().ok()?)))?;
            let is_inside = std::iter::successors(Some(link), |&up| tree.parent(up)).any(|up| up == item);
            (!is_inside).then_some((item, path))
        })
        .collect()
}

/// Resolves `.` and `..` by name alone, so it also works when the target is gone.
fn without_dots(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => drop(plain.pop()),
            part => plain.push(part),
        }
    }
    plain
}

/// Files that hold everything in Docker or in a Linux system on Windows.
pub(crate) const VIRTUAL_DISKS: [&str; 2] = ["ext4.vhdx", "docker_data.vhdx"];

/// Whether a path is inside a folder that belongs to the system or to installed programs.
pub(crate) fn is_system_path(path: &str) -> bool {
    is_on_system(&components(path))
}

fn is_on_system(path: &[String]) -> bool {
    const PLACES: [&str; 8] = ["windows", "program files", "program files (x86)", "programdata", "applications", "usr", "opt", "var"];
    path.iter().find(|part| !part.ends_with(':')).is_some_and(|first| PLACES.contains(&first.as_str()))
}

fn components(path: &str) -> Vec<String> {
    path.split(['\\', '/']).filter(|part| !part.is_empty()).map(str::to_lowercase).collect()
}

struct Finder<'a> {
    tree: &'a Tree,
    /// Lowercase parts of the root's path.
    root: Vec<String>,
    now: u64,
}

impl Finder<'_> {
    fn examine(&self, id: NodeId) -> Option<Finding> {
        self.by_name(id).or_else(|| self.by_contents(id))
    }

    /// Finds folders that people can call anything, by a file that only one kind of program writes.
    fn by_contents(&self, id: NodeId) -> Option<Finding> {
        let finding = |rule, ids: Vec<NodeId>, claims| (!ids.is_empty()).then_some(Finding { rule, claims, ids });
        if self.has(id, ".rustc_info.json") && !self.is_installed(id) {
            // People keep their own files in here too, so only the folders that Cargo builds in are offered.
            return finding(Rule::CargoTarget, self.cargo_output(id), id);
        }
        if self.has(id, "trim.txt") && self.has(id, "readme") && self.has(id, "00") {
            return finding(Rule::GoBuildCache, vec![id], id);
        }
        let disks: Vec<NodeId> = VIRTUAL_DISKS.iter().filter_map(|name| self.child(id, name)).collect();
        let first = *disks.first()?;
        finding(Rule::VirtualDisks, disks, first).filter(|_| !self.is_on_system(first))
    }

    /// Decides from a folder's name which evidence to look for.
    fn by_name(&self, id: NodeId) -> Option<Finding> {
        let name = if id == ROOT { self.root.last()?.clone() } else { self.tree.name(id).to_lowercase() };
        let folder = |rule, is_match: bool| is_match.then(|| Finding { rule, claims: id, ids: vec![id] });
        let contents = |rule, ids: Vec<NodeId>| (!ids.is_empty()).then_some(Finding { rule, claims: id, ids });
        match name.as_str() {
            "temp" if self.path_ends(id, &["appdata", "local", "temp"]) || self.is_on_drive(id, &["windows", "temp"]) => {
                contents(Rule::Temp, self.old_children(id, TEMP_IS_OLD_AFTER))
            }
            "tmp" if self.is_on_drive(id, &["tmp"]) || self.is_on_drive(id, &["var", "tmp"]) => {
                contents(Rule::Temp, self.old_children(id, TEMP_IS_OLD_AFTER))
            }

            "cache" => folder(Rule::BrowserCache, self.has(id, "cache_data") && self.has_beside(id, "preferences"))
                .or_else(|| folder(Rule::PackageCache, self.path_ends(id, &[".bun", "install", "cache"])))
                .or_else(|| folder(Rule::PackageCache, self.path_ends(id, &["yarn", "cache"]) && self.has_any(id, &["v6", "v4", "v1"])))
                .or_else(|| folder(Rule::PackageCache, self.path_ends(id, &["uv", "cache"]) && self.has(id, "cachedir.tag")))
                .or_else(|| {
                    let is_pip = self.path_ends(id, &["pip", "cache"]) && self.has_any(id, &["http", "http-v2", "wheels"]);
                    folder(Rule::PackageCache, is_pip)
                }),
            "code cache" => folder(Rule::BrowserCache, self.has(id, "js") && self.has_beside(id, "preferences")),
            "gpucache" => folder(Rule::BrowserCache, self.has(id, "data_0") && self.has_beside(id, "preferences")),
            "cache2" => folder(Rule::BrowserCache, self.has(id, "entries") && self.path_has(id, "profiles")),

            "_cacache" => folder(Rule::PackageCache, self.has(id, "index-v5") && self.has(id, "content-v2")),
            "store" => {
                let rule = if self.children(id).any(|v| self.has(v, "links")) { Rule::PnpmTools } else { Rule::PackageCache };
                folder(rule, self.path_ends(id, &["pnpm", "store"]) && self.children(id).any(|v| self.has(v, "files")))
            }
            "registry" if self.path_ends(id, &[".cargo", "registry"]) && self.has(id, "index") => {
                contents(Rule::PackageCache, ["cache", "src"].iter().filter_map(|n| self.child(id, n)).collect())
            }
            "packages" => folder(Rule::PackageCache, self.path_ends(id, &[".nuget", "packages"])),
            "caches" => folder(Rule::PackageCache, self.path_ends(id, &[".gradle", "caches"]) && self.children(id).any(|c| self.name(c).starts_with("modules-"))),

            "mod" => folder(Rule::PackageCache, self.path_ends(id, &["pkg", "mod"]) && self.child(id, "cache").is_some_and(|c| self.has(c, "download"))),
            "downloads" if [".cache", "caches"].iter().any(|cache| self.path_ends(id, &[cache, "homebrew", "downloads"])) => folder(Rule::PackageCache, true),
            "downloads" if self.path_ends(id, &["mise", "downloads"]) => folder(Rule::PackageCache, self.has_beside(id, "installs")),

            "d3dscache" => folder(Rule::ShaderCache, self.path_ends(id, &["appdata", "local", "d3dscache"])),
            "dxcache" | "glcache" | "computecache" => folder(Rule::ShaderCache, self.path_has(id, "nvidia") || self.path_has(id, ".nv")),
            "mesa_shader_cache" | "mesa_shader_cache_db" => folder(Rule::ShaderCache, self.path_has(id, ".cache")),

            "node_modules" => {
                let lock_files = ["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"];
                let is_project = self.has_beside(id, "package.json") && self.has_any_beside(id, &lock_files);
                folder(self.in_project(id, Rule::NodeModules)?, is_project)
            }
            // The engine comes with folders of the same name that it needs.
            "intermediate" | "deriveddatacache" => {
                let is_project = self.siblings(id).any(|s| self.name(s).ends_with(".uproject"));
                folder(Rule::UnrealOutput, is_project && !self.path_has(id, "engine") && !self.is_installed(id))
            }
            "bin" | "obj" => {
                let is_output = if name == "obj" { self.has(id, "project.assets.json") } else { self.has_any(id, &["debug", "release"]) };
                let has_project = || self.siblings(id).any(|s| [".csproj", ".fsproj", ".vbproj"].iter().any(|e| self.name(s).ends_with(e)));
                folder(Rule::DotNetOutput, is_output && has_project() && !self.is_installed(id))
            }
            ".venv" | "venv" => {
                let lists = ["pyproject.toml", "requirements.txt", "uv.lock", "pipfile", "setup.py", "environment.yml"];
                let is_project = self.has(id, "pyvenv.cfg") && self.has_any_beside(id, &lists);
                folder(self.in_project(id, Rule::PythonEnvironment)?, is_project)
            }
            "__pycache__" => {
                let only_bytecode = self.children(id).all(|c| self.name(c).ends_with(".pyc") || self.name(c).ends_with(".nbi") || self.name(c).ends_with(".nbc"));
                folder(Rule::PythonBytecode, only_bytecode && !self.is_installed(id))
            }
            ".next" => {
                let is_output = self.has_beside(id, "package.json") && self.has_any(id, &["build-manifest.json", "build_id", "cache"]);
                folder(self.in_project(id, Rule::WebOutput)?, is_output)
            }
            "dist" => {
                let builders = ["vite.config.", "webpack.config.", "rollup.config.", "tsup.config.", "tsdown.config.", "rspack.config."];
                let has_builder = || self.siblings(id).any(|s| builders.iter().any(|b| self.name(s).starts_with(b)));
                let is_output = self.has_beside(id, "package.json") && self.has_beside(id, "src") && has_builder();
                folder(self.in_project(id, Rule::WebOutput)?, is_output)
            }

            "download" if self.is_on_drive(id, &["windows", "softwaredistribution", "download"]) && self.has_beside(id, "datastore") => {
                contents(Rule::WindowsUpdate, self.tree.children(id).collect())
            }
            "crashdumps" if self.path_ends(id, &["appdata", "local", "crashdumps"]) => contents(Rule::CrashDumps, self.files(id, &[".dmp"])),
            "minidump" if self.is_on_drive(id, &["windows", "minidump"]) => contents(Rule::CrashDumps, self.files(id, &[".dmp"])),
            "windows" if self.is_on_drive(id, &["windows"]) => self
                .child(id, "memory.dmp")
                .map(|dump| Finding { rule: Rule::CrashDumps, claims: dump, ids: vec![dump] }),
            "reportarchive" | "reportqueue" if self.path_ends(id, &["microsoft", "windows", "wer", &name]) => {
                contents(Rule::CrashDumps, self.tree.children(id).collect())
            }
            "windows.old" => folder(Rule::PreviousWindows, self.is_on_drive(id, &["windows.old"]) && self.has_any(id, &["windows", "users"])),
            "downloads" if self.path_ends_in_home(id) => {
                let installers = self.files(id, &[".exe", ".msi", ".msix", ".appx", ".iso", ".dmg", ".pkg", ".deb", ".rpm", ".appimage"]);
                let old: Vec<NodeId> = installers.into_iter().filter(|&f| self.is_older(f, INSTALLER_IS_OLD_AFTER)).collect();
                // Only the installers are claimed, so other rules still see the rest of the folder.
                Some(old).filter(|old| !old.is_empty()).map(|ids| Finding { rule: Rule::OldInstallers, claims: ids[0], ids })
            }
            "$recycle.bin" if self.is_on_drive(id, &["$recycle.bin"]) => {
                let deleted = self.children(id).flat_map(|user| self.children(user)).filter(|&f| self.name(f) != "desktop.ini");
                contents(Rule::RecycleBin, deleted.collect())
            }
            ".trash" => contents(Rule::RecycleBin, if self.is_home(self.tree.parent(id)?) { self.tree.children(id).collect() } else { Vec::new() }),
            "files" if self.path_ends(id, &[".local", "share", "trash", "files"]) => contents(Rule::RecycleBin, self.tree.children(id).collect()),
            _ => None,
        }
    }

    fn name(&self, id: NodeId) -> String {
        self.tree.name(id).to_lowercase()
    }

    fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
        self.tree.children(id)
    }

    fn siblings(&self, id: NodeId) -> impl Iterator<Item = NodeId> {
        self.tree.parent(id).into_iter().flat_map(|parent| self.tree.children(parent)).filter(move |&s| s != id)
    }

    fn child(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.children(id).find(|&c| self.tree.name(c).eq_ignore_ascii_case(name))
    }

    fn has(&self, id: NodeId, name: &str) -> bool {
        self.child(id, name).is_some()
    }

    fn has_any(&self, id: NodeId, names: &[&str]) -> bool {
        names.iter().any(|name| self.has(id, name))
    }

    fn has_beside(&self, id: NodeId, name: &str) -> bool {
        self.tree.parent(id).is_some_and(|parent| self.has(parent, name))
    }

    fn has_any_beside(&self, id: NodeId, names: &[&str]) -> bool {
        names.iter().any(|name| self.has_beside(id, name))
    }

    /// Folders like `debug` and `release`, which are one level deeper when Cargo builds for another platform.
    fn cargo_output(&self, target: NodeId) -> Vec<NodeId> {
        let is_output = |&f: &NodeId| self.has_any(f, &[".cargo-lock", ".fingerprint"]);
        let output_in = |f: NodeId| if is_output(&f) { vec![f] } else { self.children(f).filter(is_output).collect() };
        self.children(target).flat_map(output_in).collect()
    }

    fn files(&self, id: NodeId, extensions: &[&str]) -> Vec<NodeId> {
        let is_wanted = |&f: &NodeId| !self.tree.is_dir(f) && extensions.iter().any(|e| self.name(f).ends_with(e));
        self.children(id).filter(is_wanted).collect()
    }

    /// Lowercase parts of the path, from the drive down.
    fn path(&self, id: NodeId) -> Vec<String> {
        let mut parts: Vec<String> = std::iter::successors(Some(id), |&up| self.tree.parent(up))
            .take_while(|&up| up != ROOT)
            .map(|up| self.name(up))
            .collect();
        parts.extend(self.root.iter().rev().cloned());
        parts.reverse();
        parts
    }

    fn path_ends(&self, id: NodeId, end: &[&str]) -> bool {
        self.path(id).iter().map(String::as_str).collect::<Vec<_>>().ends_with(end)
    }

    fn path_has(&self, id: NodeId, part: &str) -> bool {
        self.path(id).iter().any(|p| p == part)
    }

    /// Whether the folder sits at exactly this place below the drive.
    fn is_on_drive(&self, id: NodeId, parts: &[&str]) -> bool {
        let path = self.path(id);
        let below = if path.first().is_some_and(|p| p.ends_with(':')) { &path[1..] } else { &path[..] };
        below == parts
    }

    fn is_home(&self, id: NodeId) -> bool {
        let path = self.path(id);
        matches!(path.as_slice(), [.., users, _] if (users == "users" || users == "home") && path.len() <= 3)
    }

    fn path_ends_in_home(&self, downloads: NodeId) -> bool {
        match self.tree.parent(downloads) {
            Some(parent) => self.is_home(parent),
            None => matches!(self.root.as_slice(), [.., users, _, _] if users == "users" || users == "home"),
        }
    }

    fn is_older(&self, id: NodeId, age: u64) -> bool {
        let modified = u64::from(self.tree.info(id).modified);
        modified != 0 && modified + age < self.now
    }

    /// Children in which nothing at all changed for `age` seconds.
    fn old_children(&self, id: NodeId, age: u64) -> Vec<NodeId> {
        self.children(id).filter(|&child| self.is_all_older(child, age)).collect()
    }

    fn is_all_older(&self, id: NodeId, age: u64) -> bool {
        let mut pending = vec![id];
        while let Some(at) = pending.pop() {
            if !self.is_older(at, age) || self.tree.is_unreadable(at) {
                return false;
            }
            pending.extend(self.children(at));
        }
        true
    }

    /// Whether this is inside a folder that belongs to the system or to installed programs.
    fn is_on_system(&self, id: NodeId) -> bool {
        is_on_system(&self.path(id))
    }

    /// Whether a program was installed here, so nothing in it is ours to suggest.
    fn is_installed(&self, id: NodeId) -> bool {
        const PLACES: [&str; 13] = [
            "appdata", "steamapps", "scoop", "chocolatey", "extensions", "plugins", "global", "site-packages", "lib", "library",
            "node_modules", "miniconda3", "anaconda3",
        ];
        let path = self.path(id);
        let above = &path[..path.len().saturating_sub(1)];
        self.is_on_system(id) || above.iter().any(|part| PLACES.contains(&part.as_str()))
    }

    /// The rule for packages or build output that belong to a project. Tools keep their own
    /// packages in folders like `.vscode`, so there only a Git checkout counts, and its owner has
    /// to look at it first.
    fn in_project(&self, id: NodeId, rule: Rule) -> Option<Rule> {
        if self.is_installed(id) {
            return None;
        }
        let above = || std::iter::successors(self.tree.parent(id), |&up| self.tree.parent(up));
        let is_hidden = |up: NodeId| up != ROOT && self.tree.name(up).starts_with('.');
        if !above().any(is_hidden) && !self.root.iter().any(|part| part.starts_with('.')) {
            return Some(rule);
        }
        above().take_while(|&up| !is_hidden(up)).any(|up| self.has(up, ".git")).then_some(Rule::HiddenProjects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::sample_tree;
    use std::fs;

    fn report(paths: &[&str]) -> Report {
        // A path that starts with a slash is from Linux, and the others are on drive C.
        let root = if paths[0].starts_with('/') { "/" } else { "C:\\" };
        let rows: Vec<String> =
            paths.iter().map(|p| format!("\"{root}{}\",10,4096,2020/01/01 10:00:00,32,0,0", p.trim_start_matches('/'))).collect();
        Report::new(sample_tree(&format!("\"{root}\",0,0,,16,0,0\n{}", rows.join("\n"))))
    }

    fn suggest(paths: &[&str]) -> Vec<(String, Vec<String>, Vec<String>)> {
        let report = report(paths);
        let show = |ids: &[NodeId]| {
            let mut paths: Vec<_> = ids.iter().map(|&id| report.tree.path(id).to_string_lossy().trim_start_matches("C:\\").to_owned()).collect();
            paths.sort();
            paths
        };
        let mut all: Vec<_> = report.suggestions().into_iter().map(|s| (s.title, show(&s.ids), show(&s.keep))).collect();
        all.sort();
        all
    }

    fn only(title: &str, ids: &[&str]) -> (String, Vec<String>, Vec<String>) {
        (title.to_owned(), ids.iter().map(|s| s.to_string()).collect(), Vec::new())
    }

    #[test]
    fn finds_leftovers_that_have_evidence() {
        let found = suggest(&[
            r"Users\me\AppData\Local\Temp\left\over.tmp",
            r"Users\me\.cargo\registry\index\x",
            r"Users\me\.cargo\registry\cache\serde.crate",
            r"Users\me\code\app\package.json",
            r"Users\me\code\app\bun.lock",
            r"Users\me\code\app\node_modules\a\node_modules\b\index.js",
            r"Users\me\.tool\projects\rust\target\.rustc_info.json",
            r"Users\me\.tool\projects\rust\target\debug\.cargo-lock",
            r"Users\me\.tool\projects\web\.git\HEAD",
            r"Users\me\.tool\projects\web\package.json",
            r"Users\me\.tool\projects\web\yarn.lock",
            r"Users\me\.tool\projects\web\node_modules\a\index.js",
            r"Users\me\Downloads\setup.exe",
            r"Users\me\Downloads\photo.jpg",
            r"Users\me\AppData\Local\Chrome\User Data\Default\Preferences",
            r"Users\me\AppData\Local\Chrome\User Data\Default\Cache\Cache_Data\f_1",
            r"$Recycle.Bin\S-1\$R1.zip",
            r"$Recycle.Bin\S-1\desktop.ini",
        ]);
        assert_eq!(
            found,
            [
                only("Browser and app caches", &[r"Users\me\AppData\Local\Chrome\User Data\Default\Cache"]),
                only("Old installers in Downloads", &[r"Users\me\Downloads\setup.exe"]),
                only("Old temporary files", &[r"Users\me\AppData\Local\Temp\left"]),
                only("Package manager caches", &[r"Users\me\.cargo\registry\cache"]),
                only("Packages and build output in hidden folders", &[r"Users\me\.tool\projects\web\node_modules"]),
                only("Recycle bin", &[r"$Recycle.Bin\S-1\$R1.zip"]),
                only("Rust build folders", &[r"Users\me\.tool\projects\rust\target\debug"]),
                only("node_modules folders", &[r"Users\me\code\app\node_modules"]),
            ]
        );
    }

    #[test]
    fn a_matching_name_is_not_enough() {
        let found = suggest(&[
            // Folders that only share a name with something rebuildable.
            r"Users\me\photos\target\a.jpg",
            r"Users\me\photos\dist\a.jpg",
            r"Users\me\photos\bin\Debug\a.exe",
            r"Users\me\Documents\Temp\thesis.docx",
            r"Users\me\code\app\node_modules\a\index.js",
            // Installed programs that carry their own packages.
            r"Users\me\.vscode\extensions\x\package.json",
            r"Users\me\.vscode\extensions\x\package-lock.json",
            r"Users\me\.vscode\extensions\x\node_modules\a\index.js",
            r"Program Files\App\package.json",
            r"Program Files\App\yarn.lock",
            r"Program Files\App\node_modules\a\index.js",
            r"Program Files\Docker\ext4.vhdx",
        ]);
        assert_eq!(found, []);
    }

    #[test]
    fn only_what_cargo_built_is_offered_from_a_target_folder() {
        let found = suggest(&[
            r"Users\me\code\rust\target\.rustc_info.json",
            r"Users\me\code\rust\target\banner.png",
            r"Users\me\code\rust\target\sketches\tree.svg",
            r"Users\me\code\rust\target\release\.cargo-lock",
            r"Users\me\code\rust\target\x86_64-unknown-linux-gnu\debug\.cargo-lock",
            r"Users\me\code\rust\target\x86_64-unknown-linux-gnu\app.zip",
        ]);
        let built = [r"Users\me\code\rust\target\release", r"Users\me\code\rust\target\x86_64-unknown-linux-gnu\debug"];
        assert_eq!(found, [only("Rust build folders", &built)]);
    }

    #[test]
    fn a_pnpm_store_that_tools_run_from_needs_a_review() {
        let store = r"Users\me\AppData\Local\pnpm\store";
        let files = format!(r"{store}\v11\files\00\a");
        let tool = format!(r"{store}\v11\links\@\pnpm\12.6.0\ab\node_modules\pnpm\pnpm.exe");
        assert_eq!(suggest(&[&files]), [only("Package manager caches", &[store])]);
        assert_eq!(suggest(&[&files, &tool]), [only("pnpm store with installed tools", &[store])]);
        assert_eq!(report(&[&files, &tool]).suggestions()[0].safety, Safety::Review);
    }

    #[test]
    fn caches_are_known_by_what_is_in_them() {
        let found = suggest(&[
            "/home/me/.cache/review/target-3/.rustc_info.json",
            "/home/me/.cache/review/target-3/debug/.cargo-lock",
            "/home/me/.cache/review/go-cache/README",
            "/home/me/.cache/review/go-cache/trim.txt",
            "/home/me/.cache/review/go-cache/00/00ab-d",
            "/home/me/code/go-build/main.go",
            "/home/me/code/garden/trim.txt",
            "/home/me/code/garden/README",
        ]);
        let expected = [
            only("Go build and lint caches", &["/home/me/.cache/review/go-cache"]),
            only("Rust build folders", &["/home/me/.cache/review/target-3/debug"]),
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn finds_downloads_that_tools_keep() {
        let found = suggest(&[
            "/home/me/go/pkg/mod/cache/download/a.zip",
            "/home/me/go/pkg/mod/github.com/a/b/package.json",
            "/home/me/.cache/Homebrew/downloads/a.bottle.tar.gz",
            "/home/me/.local/share/mise/installs/node/bin",
            "/home/me/.local/share/mise/downloads/node.tar.gz",
            "/home/me/music/downloads/a.mp3",
            "/home/me/code/game/pkg/mod/main.go",
        ]);
        let downloads = ["/home/me/.cache/Homebrew/downloads", "/home/me/.local/share/mise/downloads", "/home/me/go/pkg/mod"];
        assert_eq!(found, [only("Package manager caches", &downloads)]);
    }

    #[test]
    fn finds_shader_caches_on_both_systems() {
        let windows = [
            r"Users\me\AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache",
            r"Users\me\AppData\Local\D3DSCache",
            r"Users\me\AppData\Local\NVIDIA\DXCache",
        ];
        let files = windows.map(|folder| format!(r"{folder}\a.bin"));
        assert_eq!(suggest(&[&files[0], &files[1], &files[2], r"Users\me\code\DXCache\main.c"]), [only("Shader caches", &windows)]);

        let linux = ["/home/me/.cache/mesa_shader_cache", "/home/me/.cache/nvidia/GLCache", "/home/me/.nv/ComputeCache"];
        let files = linux.map(|folder| format!("{folder}/a.bin"));
        assert_eq!(suggest(&[&files[0], &files[1], &files[2]]), [only("Shader caches", &linux)]);
    }

    #[test]
    fn unreal_build_files_are_offered_for_projects_but_not_for_the_engine() {
        let found = suggest(&[
            r"Users\me\code\game\Game.uproject",
            r"Users\me\code\game\Saved\save.sav",
            r"Users\me\code\game\Intermediate\a.obj",
            r"Users\me\code\game\DerivedDataCache\a.udd",
            r"Program Files\Sample\Sample.uproject",
            r"Program Files\Sample\Intermediate\a.obj",
            r"Users\me\Games\UE_5.9\Engine\DerivedDataCache\Compressed.ddp",
            r"Users\me\Games\UE_5.9\Engine\Plugins\PCG\PCG.uplugin",
            r"Users\me\Games\UE_5.9\Engine\Plugins\PCG\Intermediate\a.h",
            r"Users\me\Games\UE_5.9\Engine\Source\Programs\LiveLinkHub\LiveLinkHub.uproject",
            r"Users\me\Games\UE_5.9\Engine\Source\Programs\LiveLinkHub\Intermediate\a.h",
        ]);
        let built = [r"Users\me\code\game\DerivedDataCache", r"Users\me\code\game\Intermediate"];
        assert_eq!(found, [only("Unreal build files", &built)]);
    }

    #[test]
    fn what_a_link_elsewhere_leads_into_needs_a_review() {
        let dir = tempfile::tempdir().unwrap();
        // The path that a scan uses. The one from `dir` can go through a link or a short name such as `RUNNER~1`.
        let root = Report::scan(dir.path(), |_| true).unwrap().tree.path(ROOT);
        // Joined part by part, because mklink takes no forward slashes.
        let at = |path: &str| root.join(path.split('/').collect::<PathBuf>());
        let (package, crates, project) = (at(".bun/install/cache/yaml@2"), at(".cargo/registry/cache/a"), at("code/node_modules"));
        for folder in [&package, &crates, &project, &at(".cargo/registry/index")] {
            fs::create_dir_all(folder).unwrap();
        }
        for file in [package.join("index.js"), crates.join("a.crate")] {
            fs::write(file, "x".repeat(10_000)).unwrap();
        }
        #[cfg(unix)]
        let make_link = |link: &Path, target: &Path| std::os::unix::fs::symlink(target, link).unwrap();
        // Unlike a symlink, a junction needs no special rights.
        #[cfg(windows)]
        let make_link = |link: &Path, target: &Path| {
            assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).args([link, target]).output().unwrap().status.success());
        };
        // The link leads through another name of the folder, which only the disk can resolve.
        let link = project.join("yaml");
        make_link(&at("bun"), &at(".bun"));
        make_link(&link, &at("bun/install/cache/yaml@2"));

        let report = Report::scan(&root, |_| true).unwrap();
        let mut found: Vec<_> = report.suggestions().into_iter().map(|s| (s.safety, report.tree.path(s.ids[0]), s.detail)).collect();
        found.sort_by_key(|(safety, ..)| *safety);
        let [(Safety::Rebuildable, free, _), (Safety::Review, linked, why)] = &found[..] else { panic!("{found:?}") };
        assert_eq!((free, linked), (&at(".cargo/registry/cache"), &at(".bun/install/cache")));
        assert!(why.contains(&*link.to_string_lossy()), "{why}");
    }

    #[test]
    fn virtual_disks_are_shown_but_never_offered() {
        let disk = r"Users\me\AppData\Local\Docker\wsl\disk\docker_data.vhdx";
        assert_eq!(suggest(&[disk]), [("Docker and WSL disks".to_owned(), vec![], vec![disk.to_owned()])]);
    }
}
