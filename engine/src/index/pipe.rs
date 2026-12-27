//! Named pipes of this user: `bt` asks the running window through one, and a scan with administrator
//! rights hands its result back through another.

use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, SetNamedPipeHandleState,
};
use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use super::build::{default_file, scan};
use super::live::{Health, Live};
use super::{Excluded, Index, Order};
use crate::elevation::{self, ElevationError};
use crate::query::{Dialect, Query, QueryError};
use crate::scan::{Flags, Progress};

/// The argument that makes a program of ours hand over a scan. The name of the pipe follows it.
pub const HELPER_FLAG: &str = "--index-helper";

const PREFIX: &str = r"\\.\pipe\blood-tree-";
/// More than any search that a person or script writes.
const LONGEST_REQUEST: u64 = 64 << 10;

fn search_pipe() -> String {
    // Every user has an index of their own, and so has a check that keeps it elsewhere.
    let user = std::env::var("USERNAME").unwrap_or_default();
    let file = default_file().unwrap_or_default();
    format!("{PREFIX}search-{}", blake3::hash(format!("{user}\0{}", file.display()).as_bytes()).to_hex())
}

/// Creates one end of a pipe that nobody has opened yet.
fn create(name: &str, is_first: bool, mode: u32) -> io::Result<File> {
    let name: Vec<u16> = Path::new(name).as_os_str().encode_wide().chain([0]).collect();
    let access = PIPE_ACCESS_DUPLEX | if is_first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: the name ends with a NUL and outlives the call. Without a security descriptor only this user,
    // administrators and the system may write to the pipe, which opening it for a request takes.
    let handle = unsafe {
        CreateNamedPipeW(name.as_ptr(), access, mode | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 1 << 16, 1 << 16, 0, std::ptr::null())
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is new and nobody else closes it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Whether somebody opened the other end. Waits for that unless the pipe was made with `PIPE_NOWAIT`.
fn is_connected(pipe: &File) -> bool {
    // SAFETY: the handle belongs to `pipe`, and there is no overlapped request.
    let connected = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } != 0;
    // A pipe without waiting answers "no" and names the reason, even when all is well.
    io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) || connected && !is_waitless(pipe)
}

fn is_waitless(pipe: &File) -> bool {
    use windows_sys::Win32::System::Pipes::GetNamedPipeHandleStateW;
    let mut state = 0;
    // SAFETY: `state` is a valid out-parameter, and the others may be null.
    let known = unsafe {
        GetNamedPipeHandleStateW(pipe.as_raw_handle(), &mut state, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0)
    };
    known != 0 && state & PIPE_NOWAIT != 0
}

fn open(name: &str) -> io::Result<File> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // Whoever made the pipe may learn who we are, but may not act as us.
        match File::options().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(name) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            opened => return opened,
        }
    }
}

fn read_line<T: for<'a> Deserialize<'a>>(input: &mut impl BufRead) -> io::Result<T> {
    let mut line = String::new();
    input.take(LONGEST_REQUEST).read_line(&mut line)?;
    Ok(serde_json::from_str(&line)?)
}

fn write_line(out: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    out.write_all(b"\n")?;
    out.flush()
}

// Searching

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub query: String,
    pub order: Order,
    pub limit: usize,
}

#[derive(Serialize, Deserialize)]
enum Message {
    Search(Request),
    /// Someone started the program again, and wants to see the window that is already there.
    Show,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: String,
    pub size: u64,
    pub modified: u32,
    pub flags: u16,
}

impl Row {
    pub fn flags(&self) -> Flags {
        Flags(self.flags)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Answer {
    pub total: usize,
    pub rows: Vec<Row>,
    /// Every drive with how it is doing.
    pub drives: Vec<(String, Health)>,
    /// How long the search itself took, in milliseconds.
    pub took: f64,
}

/// Answers a request from an index in this process.
pub fn answer(live: &Live, request: &Request) -> Result<Answer, QueryError> {
    let query = Query::parse_for(Dialect::Live, &request.query, SystemTime::now())?;
    let health = live.health();
    let index = live.read();
    let started = Instant::now();
    let found = index.search(&query, request.order, request.limit, &AtomicBool::new(false));
    let took = started.elapsed().as_secs_f64() * 1e3;
    let row = |&id: &u32| {
        let info = index.info(id);
        Row { path: index.path(id), size: info.size, modified: info.modified, flags: info.flags.0 }
    };
    let drives = index.volumes.iter().map(|v| v.name.clone()).zip(health).collect();
    Ok(Answer { total: found.total, rows: found.ids.iter().map(row).collect(), drives, took })
}

/// Answers `bt` for as long as this process runs. Fails when another process already does. `live` gives
/// the index to search, if there is one yet, and `on_show` brings the window to the front, unless it is about to end.
pub fn serve(live: impl Fn() -> Option<Arc<Live>> + Clone + Send + 'static, on_show: impl Fn() -> bool + Clone + Send + 'static) -> io::Result<()> {
    let name = search_pipe();
    let mut next = create(&name, true, PIPE_WAIT)?;
    std::thread::spawn(move || {
        loop {
            let pipe = if is_connected(&next) { Some(next) } else { None };
            // There is always one end waiting, so that the name stays ours.
            next = match create(&name, false, PIPE_WAIT) {
                Ok(next) => next,
                Err(_) => return,
            };
            let (live, on_show) = (live.clone(), on_show.clone());
            std::thread::spawn(move || {
                let pipe = pipe?;
                let mut out = BufWriter::new(&pipe);
                match read_line(&mut BufReader::new(&pipe)).ok()? {
                    Message::Search(request) => {
                        let live = live()?;
                        live.catch_up_soon();
                        write_line(&mut out, &answer(&live, &request).map_err(|error| (error.range, error.message))).ok()
                    }
                    Message::Show => {
                        write_line(&mut out, &on_show()).ok()
                    }
                }
            });
        }
    });
    Ok(())
}

/// Asks the running window. `None` when there is none.
pub fn ask(request: &Request) -> Option<Result<Answer, QueryError>> {
    let answer: Result<Answer, (std::ops::Range<usize>, String)> = send(&open(&search_pipe()).ok()?, &Message::Search(request.clone()))?;
    Some(answer.map_err(|(range, message)| QueryError { range, message }))
}

/// Whether a window runs, even one that has no index yet.
pub fn is_running() -> bool {
    open(&search_pipe()).is_ok()
}

/// Brings the running window to the front, or waits for the end of a program that is just closing.
/// Returns whether there is a window.
pub fn show_or_wait() -> bool {
    // It may still have to write its index.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if show() {
            return true;
        }
        if !is_running() || Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Brings the running window to the front. Returns whether there is one.
pub fn show() -> bool {
    let Ok(pipe) = open(&search_pipe()) else { return false };
    let mut owner = 0;
    // SAFETY: the handle belongs to `pipe`, `owner` is a valid out-parameter, and the second call only
    // passes on the right to come to the front, which this process has from the user's click.
    unsafe {
        if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut owner) != 0 {
            AllowSetForegroundWindow(owner);
        }
    }
    send(&pipe, &Message::Show).unwrap_or(false)
}

fn send<T: for<'a> Deserialize<'a>>(pipe: &File, message: &Message) -> Option<T> {
    write_line(&mut &*pipe, message).ok()?;
    let mut answer = String::new();
    BufReader::new(pipe).read_line(&mut answer).ok()?;
    serde_json::from_str(&answer).ok()
}

// Scanning with administrator rights

#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error(transparent)]
    Elevation(#[from] ElevationError),
    #[error("the scan was cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

impl From<io::Error> for HelperError {
    fn from(error: io::Error) -> Self {
        HelperError::Failed(format!("the scan with administrator rights ended early: {error}"))
    }
}

#[derive(Serialize, Deserialize)]
struct Task {
    drives: Vec<String>,
    excluded: Excluded,
}

#[derive(Serialize, Deserialize)]
enum Report {
    Progress { files: u64, dirs: u64, allocated: u64, total: u64 },
    Failed(String),
    /// The index follows.
    Done,
}

/// Scans in a second process with administrator rights, after the user agreed to that. This process stays without them.
pub fn scan_as_admin(drives: &[String], excluded: &Excluded, mut on_progress: impl FnMut(Progress) -> bool) -> Result<Index, HelperError> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|error| HelperError::Failed(error.to_string()))?;
    let name = format!("{PREFIX}scan-{:032x}", u128::from_ne_bytes(random));
    let pipe = create(&name, true, PIPE_NOWAIT)?;
    elevation::run_elevated(&[HELPER_FLAG.into(), name.into()])?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while !is_connected(&pipe) {
        if Instant::now() > deadline {
            return Err(HelperError::Failed("the scan with administrator rights did not start".to_owned()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: the handle belongs to `pipe`, the mode outlives the call, and the other settings stay as they are.
    if unsafe { SetNamedPipeHandleState(pipe.as_raw_handle(), &PIPE_WAIT, std::ptr::null(), std::ptr::null()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    write_line(&mut &pipe, &Task { drives: drives.to_vec(), excluded: excluded.clone() })?;
    let mut input = BufReader::with_capacity(1 << 16, &pipe);
    loop {
        match read_line(&mut input)? {
            // Dropping the pipe ends the other process.
            Report::Progress { files, dirs, allocated, total } if !on_progress(Progress { files, dirs, allocated, total }) => return Err(HelperError::Cancelled),
            Report::Progress { .. } => {}
            Report::Failed(reason) => return Err(HelperError::Failed(reason)),
            Report::Done => return Ok(Index::load(&mut input).map_err(|error| HelperError::Failed(error.to_string()))?.0),
        }
    }
}

/// What the process with administrator rights does. It only reads drives, and writes to nothing but the pipe.
pub fn run_helper(pipe: &str) -> io::Result<()> {
    if !pipe.starts_with(PREFIX) || pipe[PREFIX.len()..].contains(['\\', '/']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let pipe = open(pipe)?;
    let task: Task = read_line(&mut BufReader::new(&pipe))?;
    let report = |p: Progress| Report::Progress { files: p.files, dirs: p.dirs, allocated: p.allocated, total: p.total };
    let scanned = scan(&task.drives, &task.excluded, |progress| write_line(&mut &pipe, &report(progress)).is_ok());
    match scanned {
        Ok(index) => {
            write_line(&mut &pipe, &Report::Done)?;
            index.save(&task.excluded, BufWriter::with_capacity(1 << 20, &pipe))
        }
        Err(error) => write_line(&mut &pipe, &Report::Failed(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Source, Volume};
    use super::*;
    use crate::import::sample_tree;

    #[test]
    fn a_pipe_is_only_opened_when_it_is_ours() {
        assert!(run_helper(r"C:\Windows\win.ini").is_err());
        assert!(run_helper(r"\\.\pipe\blood-tree-\..\other").is_err());
    }

    #[test]
    fn questions_get_their_answers_through_a_pipe() {
        let volume = Volume { name: "C:".to_owned(), journal: 0, next: 0 };
        let index = Index::new(vec![Source { volume, tree: sample_tree("\"C:\\a\\b.txt\",5,0,2026/01/01 00:00:00,34,0,0\n\"C:\\a\\c\",7,0,,32,0,0") }], |_, _| false);
        let live = Arc::new(Live::new(index, Excluded::default(), "unused".into()));
        let name = format!("{PREFIX}test-{}", std::process::id());
        let server = create(&name, true, PIPE_WAIT).unwrap();
        let answering = std::thread::spawn(move || {
            assert!(is_connected(&server));
            let request: Request = read_line(&mut BufReader::new(&server)).unwrap();
            write_line(&mut &server, &answer(&live, &request).unwrap()).unwrap();
        });
        let client = open(&name).unwrap();
        write_line(&mut &client, &Request { query: "b".to_owned(), order: Order::default(), limit: 9 }).unwrap();
        let answer: Answer = read_line(&mut BufReader::new(&client)).unwrap();
        answering.join().unwrap();
        assert_eq!((answer.total, answer.rows[0].path.as_str(), answer.rows[0].size), (1, r"C:\b.txt", 5));
        assert!(answer.rows[0].flags().has(Flags::HIDDEN));
    }
}
