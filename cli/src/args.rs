//! The command line's flags and commands.

use std::path::PathBuf;

use blood_tree_engine::duplicates::MatchBy;
use blood_tree_engine::query::parse_size;
use clap::{Args, Parser, Subcommand, ValueEnum};

const AFTER_HELP: &str = "\
Examples:
  bt                                   show what uses space in this folder
  bt snapshot C:\\ -o c.btsnap          save a scan
  bt find \"kind:video larger:1g\" --from c.btsnap
  bt diff c.btsnap C:\\                 show what changed since then

Exit codes: 0 done, 1 failed, 2 wrong usage or a mistake in the search.
bt never deletes or changes the files it looks at.";

#[derive(Parser)]
#[command(name = "bt", version, about = "Finds what uses space on a disk and searches files by name", after_help = AFTER_HELP)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Folder to scan [default: current folder]
    pub path: Option<PathBuf>,
    #[command(flatten)]
    pub options: Options,
}

#[derive(Args)]
pub struct Options {
    /// Read a saved snapshot or WizTree CSV. PATH selects a folder inside it
    #[arg(long, global = true, value_name = "FILE")]
    pub from: Option<PathBuf>,
    /// Skip this folder. Repeat for more folders
    #[arg(long, global = true, value_name = "FOLDER", conflicts_with = "from", value_parser = folder)]
    pub exclude: Vec<PathBuf>,
    /// Number of scan threads. 0 chooses a value for the disk
    #[arg(long, global = true, value_name = "N", default_value_t = 0)]
    pub threads: usize,
    /// Print the JSON format documented in cli/README.md
    #[arg(long, global = true)]
    pub json: bool,
    /// Print bytes instead of KB, MB and GB
    #[arg(long, global = true)]
    pub bytes: bool,
    /// Maximum entries to print. 0 prints all
    #[arg(short = 'n', long, global = true, value_name = "N", default_value_t = 20)]
    pub limit: usize,
}

impl Options {
    pub fn limit(&self) -> usize {
        if self.limit == 0 { usize::MAX } else { self.limit }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum By {
    /// Read files and compare their contents
    Content,
    /// Same name and size
    Name,
    /// Same name, size and date
    NameDate,
}

impl From<By> for MatchBy {
    fn from(by: By) -> MatchBy {
        match by {
            By::Content => MatchBy::Content,
            By::Name => MatchBy::NameAndSize,
            By::NameDate => MatchBy::NameSizeAndDate,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Modified,
    Extension,
}

impl From<SortKey> for blood_tree_engine::index::SortBy {
    fn from(key: SortKey) -> Self {
        match key {
            SortKey::Name => Self::Name,
            SortKey::Path => Self::Path,
            SortKey::Size => Self::Size,
            SortKey::Modified => Self::Modified,
            SortKey::Extension => Self::Extension,
        }
    }
}

#[derive(Args)]
pub struct Output {
    /// File to write
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Replace an existing file
    #[arg(long)]
    pub force: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// List the largest files
    Top { path: Option<PathBuf> },
    /// Show nested folders
    Tree {
        path: Option<PathBuf>,
        /// Levels to show
        #[arg(short, long, default_value_t = 2)]
        depth: usize,
    },
    /// Search by name, size, date and more
    #[command(after_help = "\
Terms: *.mp4  \"two words\"  !not  this|that  >=500m  a>100k  <2026/01/01  >today-7  =folder  /regex
Words: kind:video  ext:mp4,mkv  in:downloads  larger:1g  smaller:10k  older:1y  newer:7d  type:folder  empty:folder

Spaces mean \"and\". Put the search in quotes so the shell leaves it alone.")]
    Find { query: String, path: Option<PathBuf> },
    /// Search all indexed drives
    #[command(after_help = "\
Terms: everything that find knows, and Everything's own:
  ext:rs;toml  size:1mb..10mb  size:huge  dm:lastweek  dm:2026-12  path:src  case:Readme  ww:cat
  parent:C:\\data  child:Cargo.toml  childcount:>1000  dupe:  sizedupe:  content:needle  <a | b> !c

The first bt index asks for administrator rights once on Windows. After that nothing here needs them.
On Linux and macOS the first search builds the index, and every search brings it up to date.")]
    Search {
        query: String,
        #[arg(long, value_enum, default_value_t = SortKey::Name)]
        sort: SortKey,
        /// Z to A, largest first or newest first
        #[arg(long)]
        descending: bool,
    },
    /// Build the live search index or show its status
    Index {
        /// Drives such as C: on Windows, or folders such as /home elsewhere [default: all built-in drives except FAT32 ones]
        drives: Vec<String>,
        /// Leave out folders with this name or path. Can be repeated [default: what Everything leaves out on Windows, nothing elsewhere]
        #[arg(long, value_name = "FOLDER")]
        without: Vec<String>,
        /// Read folders one by one. This takes a minute or more instead of seconds and needs no administrator rights
        #[arg(long, hide = cfg!(not(windows)))]
        no_admin: bool,
        /// Only show how the index is doing
        #[arg(long, conflicts_with_all = ["drives", "without", "no_admin"])]
        status: bool,
    },
    /// Add up space by file type
    Types { path: Option<PathBuf> },
    /// Find files that exist more than once
    Dupes {
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = By::Content)]
        by: By,
        /// Skip files smaller than this
        #[arg(long, value_name = "SIZE", default_value = "1m", value_parser = size)]
        min_size: u64,
    },
    /// Suggest what can probably go. Prints only
    Clean { path: Option<PathBuf> },
    /// Write every file and folder as WizTree CSV, or JSON with --json
    Export {
        path: Option<PathBuf>,
        /// Write CSV, which is the default
        #[arg(long, conflicts_with = "json")]
        csv: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Create a snapshot from a WizTree CSV
    Import {
        csv: PathBuf,
        #[command(flatten)]
        output: Output,
    },
    /// Save a scan so you can compare or search it later
    Snapshot {
        path: Option<PathBuf>,
        #[command(flatten)]
        output: Output,
    },
    /// Show changes between two scans
    Diff {
        /// A snapshot, a CSV or a folder
        old: PathBuf,
        /// A snapshot, a CSV or a folder to scan now
        new: PathBuf,
    },
    /// List disks and their free space
    Volumes,
}

fn size(text: &str) -> Result<u64, String> {
    parse_size(text).ok_or_else(|| "write a size such as 500k, 10m or 1g".to_owned())
}

fn folder(text: &str) -> Result<PathBuf, String> {
    std::path::absolute(text).ok().filter(|path| path.is_dir()).ok_or_else(|| "folder not found".to_owned())
}
