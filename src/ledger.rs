//! The ledger file — DESIGN.md §4, §5.
//!
//! Append-only JSONL at `PINKI_LEDGER`, default `./.pinki/ledger.jsonl`. "The log is
//! the whole system. Copy the file and you have copied the state." So this module is
//! deliberately small: find the file, read every line, append one line.
//!
//! Writers hold the file lock from the read through the append. Readers never lock.
//! A missing file is empty to a writer and an error to a reader. A malformed line
//! stops both, except for a torn tail or the marked fragment a later writer left
//! in place. Both warn with the physical line number.
//!
//! **An event of an unknown `type` is loud but survivable.** That is a different
//! thing from a line that is not an event: it is a well-formed event this build has
//! not heard of, almost certainly written by a newer pinki. Refusing the whole file
//! over it would mean any future event type breaks every older reader on a ledger it
//! is otherwise perfectly able to read — so the line is kept as
//! [`crate::event::EventBody::Unknown`], warned about on stderr with its line number,
//! and ignored by the fold. Loud, not fatal, and never silent.

mod open;

use crate::state::{fold, State};
use jiff::Timestamp;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::event::{Event, EventBody};

/// The environment variable that relocates the ledger.
pub const ENV_VAR: &str = "PINKI_LEDGER";

/// Where the ledger lives when `PINKI_LEDGER` says nothing.
pub const DEFAULT_PATH: &str = "./.pinki/ledger.jsonl";

/// Anything that can go wrong touching the ledger.
#[derive(Debug)]
pub enum Error {
    /// The file could not be read or written.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A line was not valid JSON, or was not a pinki event.
    Malformed {
        path: PathBuf,
        line: usize,
        source: serde_json::Error,
    },
    /// An event could not be turned into JSON. Practically unreachable; kept so the
    /// append path has no `unwrap`.
    Encode { source: serde_json::Error },
    /// A read-only verb found no file at the ledger path. `path` is absolute.
    Missing { path: PathBuf, origin: Origin },
}

/// Where the ledger path came from — the one thing a reader needs to know when the
/// file is not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `PINKI_LEDGER` is unset or empty, so the path is [`DEFAULT_PATH`].
    Default,
    /// `PINKI_LEDGER` names the path.
    Env,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => {
                write!(f, "ledger {}: {source}", path.display())
            }
            Error::Malformed { path, line, source } => write!(
                f,
                "ledger {}: line {line} is not a valid pinki event: {source}",
                path.display()
            ),
            Error::Encode { source } => write!(f, "could not encode event as JSON: {source}"),
            Error::Missing {
                path,
                origin: Origin::Default,
            } => write!(
                f,
                "no ledger at {}: {ENV_VAR} is unset, so pinki looked for the default \
                 {DEFAULT_PATH} under the working directory. Run from the directory that \
                 holds .pinki/, or set {ENV_VAR} to the ledger's path. A read never creates \
                 a ledger; the first `pinki promise` does",
                path.display()
            ),
            Error::Missing {
                path,
                origin: Origin::Env,
            } => write!(
                f,
                "no ledger at {}: {ENV_VAR} names a file that does not exist. A read never \
                 creates a ledger; the first `pinki promise` does",
                path.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            Error::Malformed { source, .. } | Error::Encode { source } => Some(source),
            Error::Missing { .. } => None,
        }
    }
}

/// The ledger path for this process.
pub fn path() -> PathBuf {
    resolve_path(std::env::var_os(ENV_VAR))
}

/// The ledger path for this process, made absolute against the working directory —
/// for messages, where a relative path says nothing about which directory it meant.
pub fn absolute_path() -> PathBuf {
    absolute(&path())
}

/// `path`, absolute. Lexical only: nothing is resolved, and the file need not exist.
/// Falls back to `path` as given if the working directory cannot be read.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Which rule chose the path: [`ENV_VAR`], or the default it falls back to.
fn origin_of(from_env: Option<&OsString>) -> Origin {
    match from_env {
        Some(value) if !value.is_empty() => Origin::Env,
        _ => Origin::Default,
    }
}

/// The path rule, pulled out of the environment so it can be tested without mutating
/// process-global state from a threaded test harness.
fn resolve_path(from_env: Option<OsString>) -> PathBuf {
    match from_env {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(DEFAULT_PATH),
    }
}

#[cfg(test)]
/// Read the whole ledger from an explicit path. A missing file is zero events.
pub fn read_at(path: &Path) -> Result<Vec<Event>, Error> {
    // No file means nobody has promised anything yet.
    match read_existing_at(path, Origin::Env) {
        Err(Error::Missing { .. }) => Ok(Vec::new()),
        result => result,
    }
}

/// Read the whole ledger from the configured path, for a verb that only reads. A
/// missing file is [`Error::Missing`], never zero events.
pub fn read_existing() -> Result<Vec<Event>, Error> {
    let from_env = std::env::var_os(ENV_VAR);
    let origin = origin_of(from_env.as_ref());
    read_existing_at(&resolve_path(from_env), origin)
}

/// Read the whole ledger from an explicit path, refusing a missing file. `origin` is
/// only for the message.
pub fn read_existing_at(path: &Path, origin: Origin) -> Result<Vec<Event>, Error> {
    read_existing_snapshot_at(path, origin).map(|(events, _)| events)
}

/// Read events and the original lines that supplied them, excluding damage. The
/// contents let an A2A peer name this ledger snapshot without exposing its path.
pub fn read_existing_snapshot() -> Result<(Vec<Event>, String), Error> {
    let from_env = std::env::var_os(ENV_VAR);
    let origin = origin_of(from_env.as_ref());
    read_existing_snapshot_at(&resolve_path(from_env), origin)
}

fn read_existing_snapshot_at(path: &Path, origin: Origin) -> Result<(Vec<Event>, String), Error> {
    let bytes = existing_bytes(path, origin)?;
    let snapshot = snapshot(path, &bytes, &mut io::stderr(), None)?;
    Ok((snapshot.events, snapshot.text))
}

fn existing_bytes(path: &Path, origin: Origin) -> Result<Vec<u8>, Error> {
    match File::open(path) {
        Ok(file) => read_bytes(file).map_err(io_error(path)),
        Err(source) if source.kind() == ErrorKind::NotFound => Err(Error::Missing {
            path: absolute(path),
            origin,
        }),
        Err(source) => Err(io_error(path)(source)),
    }
}

/// Only a verified copy supplies a separate total for empty-list messages.
pub fn read_open() -> Result<(Vec<Event>, Option<usize>), Error> {
    let from_env = std::env::var_os(ENV_VAR);
    let origin = origin_of(from_env.as_ref());
    read_open_at(&resolve_path(from_env), origin, &mut io::stderr())
}

fn read_open_at(
    path: &Path,
    origin: Origin,
    warnings: &mut dyn Write,
) -> Result<(Vec<Event>, Option<usize>), Error> {
    let bytes = existing_bytes(path, origin)?;
    if let Some((events, count)) = open::load(path, &bytes, warnings) {
        return Ok((events, Some(count)));
    }
    Ok((snapshot(path, &bytes, warnings, None)?.events, None))
}

fn read_bytes(mut input: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    // A reader can reach EOF partway through an append. Look once more at
    // the same offset before diagnosing damage, without waiting for a lock.
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        input.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

struct Snapshot {
    events: Vec<Event>,
    text: String,
    // Bytes the next writer must put before its event.
    separator: String,
}

fn io_error(path: &Path) -> impl Fn(io::Error) -> Error + '_ {
    |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

// Bind the marker to the exact fragment. A subsequent edit must fail just
// like any other malformed interior line. A raw unit separator cannot occur in JSON.
fn marker(fragment: &[u8]) -> String {
    format!("\x1fpinki-torn-sha256:{:x}", Sha256::digest(fragment))
}

fn marked(line: &[u8]) -> bool {
    line.iter()
        .rposition(|&b| b == 0x1f)
        .is_some_and(|at| &line[at..] == marker(&line[..at]).as_bytes())
}

fn damaged(raw: &[u8]) -> bool {
    if let Some(line) = raw.strip_suffix(b"\n") {
        return marked(line);
    }
    // The whole line failed. Decode just the first event, even if later
    // bytes are invalid UTF-8. A missing separator is fatal, not a tear.
    Event::deserialize(&mut serde_json::Deserializer::from_slice(raw)).is_err()
}

#[derive(serde::Serialize, Deserialize)]
enum Issue {
    Unknown(usize),
    Torn(usize),
}

impl Issue {
    fn warn(&self, path: &Path, warnings: &mut dyn Write) {
        let (line, message) = match self {
            Self::Unknown(n) => (
                n,
                "unknown event type, skipped — written by a \
                newer pinki? The fold ignores it (§4); nothing was lost from the file",
            ),
            Self::Torn(n) => (n, "torn write, skipping damaged line"),
        };
        let _ = writeln!(
            warnings,
            "pinki: warning: {} line {line}: {message}",
            path.display()
        );
    }
}

fn snapshot(
    path: &Path,
    bytes: &[u8],
    warnings: &mut dyn Write,
    mut source: Option<&mut open::Source>,
) -> Result<Snapshot, Error> {
    let mut offset = 0;
    let mut events = Vec::new();
    let mut text = String::new();
    let mut separator = String::new();
    for (index, raw) in bytes.split_inclusive(|&b| b == b'\n').enumerate() {
        let start = offset;
        offset += raw.len();
        let terminated = raw.ends_with(b"\n");
        if !terminated {
            separator.push('\n');
        }
        // Decode one physical line at a time. Even a cut inside a UTF-8
        // character must leave all the preceding events readable.
        let line = std::str::from_utf8(raw).map_err(serde::de::Error::custom);
        if let Ok(blank) = &line {
            if blank.trim().is_empty() {
                text.push_str(blank);
                continue;
            }
        }
        let issue = match line
            .and_then(|line| serde_json::from_str::<Event>(line).map(|event| (line, event)))
        {
            Ok((line, event)) => {
                if let Some(input) = &mut source {
                    input.ranges.push(start..offset - usize::from(terminated));
                } else {
                    text.push_str(line);
                }
                let unknown = event.body == EventBody::Unknown;
                events.push(event);
                if !unknown {
                    continue;
                }
                Issue::Unknown(index + 1)
            }
            Err(_) if damaged(raw) => {
                if !terminated {
                    separator.insert_str(0, &marker(raw));
                }
                Issue::Torn(index + 1)
            }
            Err(source) => {
                return Err(Error::Malformed {
                    path: path.to_path_buf(),
                    line: index + 1,
                    source,
                })
            }
        };
        issue.warn(path, warnings);
        if let Some(input) = &mut source {
            input.issues.push(issue);
        }
    }
    Ok(Snapshot {
        events,
        text,
        separator,
    })
}

/// The descriptor owns the lock. Closing it on refusal, success or process
/// death releases the lock without leaving a stale lock file.
pub struct Writer {
    file: File,
    // Fields drop in declaration order. Close the file before flushing
    // warnings, even on a malformed snapshot or a refused command.
    warnings: Warnings,
    source: open::Source,
    path: PathBuf,
    separator: String,
}

#[derive(Default)]
struct Warnings(Vec<u8>);

impl Drop for Warnings {
    fn drop(&mut self) {
        let _ = io::stderr().write_all(&self.0);
    }
}

#[cfg(unix)]
fn still_current(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    let named = match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    Ok((held.dev(), held.ino()) == (named.dev(), named.ino()))
}

fn locked_file(path: &Path, create: bool, timeout: Duration) -> io::Result<File> {
    let deadline = Instant::now() + timeout;
    let mut options = OpenOptions::new();
    options.create(create).read(true).append(true);
    loop {
        let file = options.open(path)?;
        // A read/write pipe keeps its own write end alive, so the read
        // would never see EOF. Keep only a reader for validation.
        #[cfg(unix)]
        let file = {
            let kind = file.metadata()?.file_type();
            // Devices such as /dev/full can supply bytes without end.
            if kind.is_char_device() || kind.is_block_device() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "cannot use a device as a ledger",
                ));
            }
            if kind.is_fifo() {
                File::open(path)?
            } else {
                file
            }
        };
        let mut result = file.try_lock();
        while matches!(result, Err(TryLockError::WouldBlock)) {
            std::thread::sleep(Duration::from_millis(5));
            check_deadline(deadline)?;
            result = file.try_lock();
        }
        result?;
        // A rename while we waited can leave us locking the old file.
        // Other platforms omit the Unix device and inode check.
        #[cfg(unix)]
        if !still_current(&file, path)? {
            check_deadline(deadline)?;
            continue;
        }
        return Ok(file);
    }
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            ErrorKind::TimedOut,
            "timed out waiting for the ledger writer lock. Nothing was appended",
        ));
    }
    Ok(())
}

impl Writer {
    /// Only a declaration can create a missing ledger.
    pub fn open(path: &Path, create: bool) -> Result<(Self, Vec<Event>), Error> {
        Self::open_with_timeout(path, create, Duration::from_secs(30))
    }

    fn open_with_timeout(
        path: &Path,
        create: bool,
        timeout: Duration,
    ) -> Result<(Self, Vec<Event>), Error> {
        if let Some(parent) = path
            .parent()
            .filter(|p| create && !p.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).map_err(io_error(parent))?;
        }
        let file = locked_file(path, create, timeout).map_err(io_error(path))?;
        let mut writer = Self {
            file,
            warnings: Warnings::default(),
            source: open::Source::default(),
            path: path.to_path_buf(),
            separator: String::new(),
        };
        let bytes = read_bytes(&writer.file).map_err(io_error(path))?;
        let snapshot = snapshot(
            path,
            &bytes,
            &mut writer.warnings.0,
            Some(&mut writer.source),
        )?;
        writer.source.bytes = bytes;
        writer.separator = snapshot.separator;
        Ok((writer, snapshot.events))
    }

    pub fn warn(&mut self, message: fmt::Arguments<'_>) {
        let _ = writeln!(self.warnings.0, "{message}");
    }

    /// Consume the lock with the one append based on this snapshot.
    pub fn append(
        mut self,
        mut events: Vec<Event>,
        event: Event,
        now: Timestamp,
    ) -> Result<Option<State>, Error> {
        let mut line = self.separator;
        let start = line.len();
        line.push_str(&serde_json::to_string(&event).map_err(|source| Error::Encode { source })?);
        line.push('\n');
        let bytes = line.as_bytes();
        self.file.write_all(bytes).map_err(io_error(&self.path))?;
        events.push(event);
        let folded = fold(&events, now);
        let _ = self.source.save(
            &self.path,
            bytes,
            &bytes[start..bytes.len() - 1],
            &events,
            &folded,
        );
        drop(self.file);
        Ok(folded.state(events.last().unwrap().subject()))
    }
}

#[cfg(test)]
fn append_at(path: &Path, event: &Event) -> Result<(), Error> {
    let (mut writer, events) = Writer::open(path, true)?;
    writer.warnings.0.clear();
    writer
        .append(events, event.clone(), Timestamp::now())
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventBody;
    use crate::record::Promise;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A scratch directory that removes itself. No `tempfile` dependency — see
    /// Cargo.toml on why the dependency list stays this short.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("pinki-test-{}-{tag}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn promise_event(id: &str) -> Event {
        Event::new(
            "2026-08-28T20:14:03Z",
            EventBody::promise(Promise {
                id: id.into(),
                promise: "hand back a reviewed schema".into(),
                by: "…/reviewer".into(),
                to: "…/author".into(),
                on: None,
                until: "2026-09-01T17:00:00Z".into(),
                within: None,
                task: None,
                meta: None,
            }),
        )
    }

    #[test]
    fn writer_timeout() {
        let scratch = Scratch::new("timeout");
        let path = scratch.join("ledger.jsonl");
        let holder = File::create(&path).unwrap();
        holder.try_lock().unwrap();
        let limit = Duration::from_millis(25);
        let start = Instant::now();
        let err = Writer::open_with_timeout(&path, true, limit).err().unwrap();
        assert!((limit..Duration::from_secs(2)).contains(&start.elapsed()));
        assert!(err
            .to_string()
            .contains("timed out waiting for the ledger writer lock"));
        assert!(fs::read(path).unwrap().is_empty());
    }

    #[test]
    fn second_look_sees_completed_line() {
        // A writer finishes between the first EOF and the next read.
        struct Growing<'a>(&'a [u8], &'a [u8]);
        impl Read for Growing<'_> {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(out)?;
                if n == 0 {
                    self.0 = std::mem::take(&mut self.1);
                }
                Ok(n)
            }
        }
        let full = serde_json::to_vec(&promise_event("cut")).unwrap();
        let input = Growing(&full[..full.len() - 1], b"}\n");
        assert_eq!(read_bytes(input).unwrap(), [full, vec![b'\n']].concat());
    }

    #[test]
    fn default_path_when_env_is_unset_or_empty() {
        assert_eq!(resolve_path(None), PathBuf::from(DEFAULT_PATH));
        assert_eq!(
            resolve_path(Some(OsString::from(""))),
            PathBuf::from(DEFAULT_PATH)
        );
    }

    #[test]
    fn env_var_relocates_the_ledger() {
        assert_eq!(
            resolve_path(Some(OsString::from("/tmp/elsewhere.jsonl"))),
            PathBuf::from("/tmp/elsewhere.jsonl")
        );
    }

    #[test]
    fn missing_file_is_an_empty_ledger_not_an_error() {
        let scratch = Scratch::new("missing");
        let events = read_at(&scratch.join("nope/ledger.jsonl")).unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn a_reader_refuses_a_missing_file_and_names_it() {
        let scratch = Scratch::new("readmissing");
        let path = scratch.join("nope/ledger.jsonl");

        let err = read_existing_at(&path, Origin::Env).unwrap_err();
        assert!(
            matches!(&err, Error::Missing { path: named, origin: Origin::Env } if named == &path),
            "{err:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains(&path.display().to_string()), "{msg}");
        assert!(msg.contains("names a file that does not exist"), "{msg}");
        assert!(!path.exists(), "a read never creates the ledger");
    }

    #[test]
    fn a_missing_default_ledger_is_named_absolutely_and_says_the_env_is_unset() {
        let err = read_existing_at(Path::new(DEFAULT_PATH), Origin::Default).unwrap_err();
        assert!(
            matches!(
                &err,
                Error::Missing { path, origin: Origin::Default }
                    if path.is_absolute() && path.ends_with(".pinki/ledger.jsonl")
            ),
            "{err:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("PINKI_LEDGER is unset"), "{msg}");
        assert!(!msg.contains("./.pinki/ledger.jsonl:"), "{msg}");
    }

    #[test]
    fn a_reader_reads_an_empty_file_as_an_empty_ledger() {
        let scratch = Scratch::new("readempty");
        let path = scratch.join("ledger.jsonl");
        fs::write(&path, "").unwrap();
        assert!(read_existing_at(&path, Origin::Env).unwrap().is_empty());
    }

    #[test]
    fn the_source_is_the_env_only_when_it_says_something() {
        assert_eq!(origin_of(None), Origin::Default);
        assert_eq!(origin_of(Some(&OsString::from(""))), Origin::Default);
        assert_eq!(origin_of(Some(&OsString::from("x.jsonl"))), Origin::Env);
    }

    #[test]
    fn append_creates_parents_then_reads_back() {
        let scratch = Scratch::new("append");
        let path = scratch.join("deep/nested/.pinki/ledger.jsonl");

        append_at(&path, &promise_event("pnk_000001")).unwrap();
        append_at(&path, &promise_event("pnk_000002")).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 2, "one compact line per event: {raw}");
        assert!(raw.ends_with('\n'), "every line is newline-terminated");
        assert!(
            !raw.contains("\n  "),
            "lines are compact, not pretty: {raw}"
        );

        let events = read_at(&path).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].subject(), "pnk_000001");
        assert_eq!(events[1].subject(), "pnk_000002");
    }

    #[test]
    fn blank_and_whitespace_lines_are_skipped() {
        let scratch = Scratch::new("blank");
        let path = scratch.join("ledger.jsonl");
        let line = serde_json::to_string(&promise_event("pnk_000001")).unwrap();
        fs::write(&path, format!("\n{line}\n   \n\t\n{line}\n\n")).unwrap();

        let events = read_at(&path).unwrap();
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn malformed_line_is_loud_and_names_file_and_line_number() {
        let scratch = Scratch::new("malformed");
        let path = scratch.join("ledger.jsonl");
        let good = serde_json::to_string(&promise_event("pnk_000001")).unwrap();
        fs::write(&path, format!("{good}\n{{not json\n{good}\n")).unwrap();

        let err = read_at(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("line 2"), "{msg}");
        assert!(msg.contains("ledger.jsonl"), "{msg}");
        match err {
            Error::Malformed { line, .. } => assert_eq!(line, 2),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    #[test]
    fn blank_lines_do_not_shift_the_reported_line_number() {
        let scratch = Scratch::new("lineno");
        let path = scratch.join("ledger.jsonl");
        let good = serde_json::to_string(&promise_event("pnk_000001")).unwrap();
        fs::write(&path, format!("\n\n{good}\n\n{{ nope\n")).unwrap();

        match read_at(&path).unwrap_err() {
            Error::Malformed { line, .. } => assert_eq!(line, 5),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    #[test]
    fn a_parent_that_is_already_a_file_is_an_io_error_naming_it() {
        let scratch = Scratch::new("parentfile");
        let blocker = scratch.join("blocker");
        fs::write(&blocker, "").unwrap();

        // A reader must distinguish a bad path from a missing ledger.
        assert!(matches!(
            read_at(&blocker.join("ledger.jsonl")),
            Err(Error::Io { .. })
        ));

        // `.pinki/` cannot be created under something that is not a directory.
        let err =
            append_at(&blocker.join("ledger.jsonl"), &promise_event("pnk_000001")).unwrap_err();
        assert!(err.to_string().contains("blocker"), "{err}");
        assert!(
            matches!(&err, Error::Io { path, .. } if path == &blocker),
            "the error should name the directory it could not create: {err:?}"
        );
    }

    #[test]
    fn a_ledger_path_that_is_a_directory_cannot_be_opened_for_append() {
        let scratch = Scratch::new("appenddir");
        let path = scratch.join("ledger.jsonl");
        fs::create_dir_all(&path).unwrap();

        let err = append_at(&path, &promise_event("pnk_000001")).unwrap_err();
        assert!(err.to_string().contains("ledger.jsonl"), "{err}");
        assert!(matches!(err, Error::Io { .. }), "{err:?}");
    }

    /// `/dev/full` accepts the open and refuses the bytes, which is the only way to
    /// reach a failing write without filling a real disk. Linux-only because the
    /// device is: elsewhere there is nothing to ask.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_that_cannot_land_is_an_io_error() {
        // Reading /dev/full produces zeros forever. Exercise the write
        // directly, after checking that the ledger refuses the device.
        let path = Path::new("/dev/full");
        let event = promise_event("pnk_000001");
        let err = append_at(path, &event).unwrap_err();
        assert!(err.to_string().contains("device"), "{err}");
        let writer = Writer {
            file: OpenOptions::new().append(true).open(path).unwrap(),
            path: path.to_path_buf(),
            separator: String::new(),
            warnings: Warnings::default(),
            source: open::Source::default(),
        };
        let err = writer
            .append(Vec::new(), event, Timestamp::now())
            .unwrap_err();
        assert!(err.to_string().contains("/dev/full"), "{err}");
        assert!(matches!(err, Error::Io { .. }), "{err:?}");
    }

    #[test]
    fn a_ledger_path_with_no_parent_creates_no_directory() {
        // A path with no parent at all. Nothing to create, so append goes straight to
        // the open — which `/` refuses, proving the directory step was skipped.
        let err = append_at(Path::new("/"), &promise_event("pnk_000001")).unwrap_err();
        assert!(matches!(err, Error::Io { .. }), "{err:?}");
    }

    #[test]
    fn an_io_error_names_the_path_it_was_touching() {
        let err = Error::Io {
            path: PathBuf::from("/tmp/ledger.jsonl"),
            source: std::io::Error::new(ErrorKind::PermissionDenied, "denied"),
        };
        assert_eq!(err.to_string(), "ledger /tmp/ledger.jsonl: denied");
    }

    #[test]
    fn an_encode_error_says_the_event_could_not_be_encoded() {
        let err = Error::Encode {
            source: not_an_event(),
        };
        assert!(
            err.to_string()
                .starts_with("could not encode event as JSON: "),
            "{err}"
        );
    }

    #[test]
    fn every_error_variant_hands_back_its_source() {
        use std::error::Error as _;

        let io = Error::Io {
            path: PathBuf::from("/tmp/ledger.jsonl"),
            source: std::io::Error::new(ErrorKind::PermissionDenied, "denied"),
        };
        let malformed = Error::Malformed {
            path: PathBuf::from("/tmp/ledger.jsonl"),
            line: 2,
            source: not_an_event(),
        };
        let encode = Error::Encode {
            source: not_an_event(),
        };

        assert!(io.source().is_some(), "an Io error keeps the io::Error");
        assert!(
            malformed.source().is_some(),
            "a Malformed error keeps the parse failure"
        );
        assert!(
            encode.source().is_some(),
            "an Encode error keeps the serde failure"
        );

        let missing = Error::Missing {
            path: PathBuf::from("/tmp/ledger.jsonl"),
            origin: Origin::Default,
        };
        assert!(
            missing.source().is_none(),
            "a Missing error wraps nothing: the absence is the whole fact"
        );
    }

    /// A `serde_json::Error`, for the variants that carry one. There is no constructor
    /// for these, so one is made the only way it can be: by failing a parse.
    fn not_an_event() -> serde_json::Error {
        serde_json::from_str::<Event>("{}").unwrap_err()
    }

    #[test]
    fn a_json_line_that_is_not_a_pinki_event_is_also_malformed() {
        let scratch = Scratch::new("notevent");
        let path = scratch.join("ledger.jsonl");
        // No `ts`, and a `promise` body missing every field it needs. This is not an
        // event of an unknown type; it is not an event.
        fs::write(&path, "{\"type\":\"promise\"}\n").unwrap();
        assert!(matches!(
            read_at(&path).unwrap_err(),
            Error::Malformed { line: 1, .. }
        ));
    }

    #[test]
    fn an_unknown_event_type_is_kept_and_costs_nothing_else_in_the_file() {
        let scratch = Scratch::new("unknowntype");
        let path = scratch.join("ledger.jsonl");
        let good = serde_json::to_string(&promise_event("pnk_000001")).unwrap();
        // A line a newer pinki might write. An older reader must still be able to read
        // the promise above and below it — refusing the whole file would make every
        // future event type a breaking change for every older reader.
        fs::write(
            &path,
            format!(
                "{good}\n{{\"ts\":\"2026-08-28T20:14:03Z\",\"type\":\"frobnicate\",\"promise\":\"pnk_000001\",\"wat\":1}}\n{good}\n"
            ),
        )
        .unwrap();

        let events = read_at(&path).unwrap();
        assert_eq!(events.len(), 3, "every line is read");
        assert_eq!(events[1].body, EventBody::Unknown);
        // It claims no subject, so it can never be mistaken for an event about a
        // promise — including by the id minter, which asks the log what is spoken for.
        assert_eq!(events[1].subject(), "");
        assert_eq!(events[1].ts, "2026-08-28T20:14:03Z");
    }

    #[test]
    fn random_open_histories() {
        use crate::event::CorrectAs;
        use crate::state::fold;
        use jiff::Timestamp;
        let scratch = Scratch::new("histories");
        let path = scratch.join("log");
        let copy = path.with_added_extension("open");
        let mut seed = 0x41ce_0007u32;
        let mut pick = |n| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as usize % n
        };
        let ts = "2026-08-28T20:14:03Z";
        let now: Timestamp = ts.parse().unwrap();
        for case in 0..2000 {
            let mut events = vec![
                promise_event("closed"),
                Event::new(ts, EventBody::cancelled("closed", "a", "done")),
            ];
            let ids = ["a", "b", "c", "d", "e"];
            for (i, id) in ids.iter().enumerate() {
                let mut event = promise_event(id);
                // The first declaration is independent. Start with a chain,
                // then allow branches, forward references and cycles.
                if let (Some(prev), EventBody::Promise(p)) = (i.checked_sub(1), &mut event.body) {
                    let parent = if i <= 2 { prev } else { pick(ids.len()) };
                    p.on = Some(ids[parent].into());
                    p.within = Some(format!("PT{}S", 1 + pick(30)));
                }
                events.push(event);
            }
            let mut tail = vec![
                EventBody::satisfied("a", "a", vec!["ok".into()]),
                EventBody::cancelled("b", "a", "done"),
                EventBody::satisfied("b", "a", vec!["again".into()]),
                EventBody::correction("b", CorrectAs::Satisfied, "a", "fixed", None),
                EventBody::violated("b", "peer", None),
                EventBody::amend("c", "a", "2026-08-28T20:15:00Z", None),
                EventBody::violated("c", "peer", None),
                EventBody::Unknown,
            ];
            for _ in 0..pick(6) {
                let id = ids[pick(ids.len())];
                tail.push(match pick(4) {
                    0 => EventBody::cancelled(id, "a", "done"),
                    1 => EventBody::amend(id, "a", ts, None),
                    2 => EventBody::violated(id, "peer", None),
                    _ => EventBody::correction(id, CorrectAs::Released, "a", "oops", None),
                });
            }
            while !tail.is_empty() {
                events.push(Event::new(ts, tail.swap_remove(pick(tail.len()))));
            }
            let mut bytes = Vec::new();
            for event in &events {
                serde_json::to_writer(&mut bytes, event).unwrap();
                bytes.push(b'\n');
            }
            fs::write(&path, bytes).unwrap();
            append_at(&path, &promise_event("last")).unwrap();
            let mut warnings = Vec::new();
            let (cached, count) = read_open_at(&path, Origin::Env, &mut warnings).unwrap();
            assert_eq!(count, Some(7), "cache miss in case {case}");
            fs::remove_file(&copy).unwrap();
            let mut expected = Vec::new();
            let (full, miss) = read_open_at(&path, Origin::Env, &mut expected).unwrap();
            assert_eq!(miss, None);
            assert_eq!(warnings, expected);
            for seconds in [0, 15, 600] {
                let at = Timestamp::from_second(now.as_second() + seconds).unwrap();
                let render = |events: &[Event]| {
                    let folded = fold(events, at);
                    let rows: Vec<_> = folded.iter().filter(|v| v.state.is_open()).collect();
                    let mut out = Vec::new();
                    for json in [false, true] {
                        crate::verbs::flat(&rows, json, |line| writeln!(out, "{line}").unwrap())
                            .unwrap();
                    }
                    out
                };
                assert_eq!(render(&cached), render(&full), "case {case}, {at}");
            }
            // Flat ls does not print assessments. Check the retained history too.
            let partial = fold(&cached, now);
            for view in fold(&full, now).iter().filter(|v| v.state.is_open()) {
                let mut current = Some(view.id());
                let mut seen = std::collections::HashSet::new();
                while let Some(id) = current.filter(|id| seen.insert(*id)) {
                    let retained = partial.get(id).unwrap();
                    assert!(cached
                        .iter()
                        .filter(|e| e.subject() == id)
                        .eq(full.iter().filter(|e| e.subject() == id)));
                    current = retained.record.on.as_deref();
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn alias_shares_open_copy() {
        let scratch = Scratch::new("alias");
        let path = scratch.join("log");
        let alias = scratch.join("alias");
        append_at(&path, &promise_event("first")).unwrap();
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        append_at(&alias, &promise_event("second")).unwrap();
        for name in [&path, &alias] {
            let (events, count) = read_open_at(name, Origin::Env, &mut Vec::new()).unwrap();
            assert_eq!(count, Some(2), "cache miss at {}", name.display());
            assert_eq!(events[1].subject(), "second");
        }
        assert!(!alias.with_added_extension("open").try_exists().unwrap());
    }
}
