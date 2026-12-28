//! The ledger file — DESIGN.md §4, §5.
//!
//! Append-only JSONL at `PINKI_LEDGER`, default `./.pinki/ledger.jsonl`. "The log is
//! the whole system. Copy the file and you have copied the state." So this module is
//! deliberately small: find the file, read every line, append one line.
//!
//! Two behaviours are load-bearing:
//!
//! - **A missing file is an empty ledger to a writer, and an error to a reader.** A
//!   verb that appends ([`read`], then [`append`]) folds a missing file as zero events,
//!   because nobody has promised anything yet and the first `promise` will create it.
//!   A verb that only reads ([`read_existing`]) refuses one instead, naming the
//!   absolute path it looked at: the default path is relative to the working
//!   directory, and "no promises" from the wrong directory is a false "you owe
//!   nothing". An empty file that exists is still an empty ledger to both.
//! - **A malformed line is loud.** §4 notes that truncating the log is lying to
//!   yourself — silently skipping a line you could not parse is the same lie told one
//!   line at a time, and it would make the fold quietly wrong. The error names the
//!   file and the 1-based line number so you can go and look at it.
//! - **An event of an unknown `type` is loud but survivable.** That is a different
//!   thing from a line that is not an event: it is a well-formed event this build has
//!   not heard of, almost certainly written by a newer pinki. Refusing the whole file
//!   over it would mean any future event type breaks every older reader on a ledger it
//!   is otherwise perfectly able to read — so the line is kept as
//!   [`crate::event::EventBody::Unknown`], warned about on stderr with its line number,
//!   and ignored by the fold. Loud, not fatal, and never silent.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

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

/// Read the whole ledger from the configured path, for a verb about to append. A
/// missing file is zero events.
pub fn read() -> Result<Vec<Event>, Error> {
    read_at(&path())
}

/// Read the whole ledger from an explicit path. A missing file is zero events.
pub fn read_at(path: &Path) -> Result<Vec<Event>, Error> {
    // No file means nobody has promised anything yet.
    Ok(read_if_present(path)?
        .map(|(events, _)| events)
        .unwrap_or_default())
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

/// Read events and the exact bytes that supplied them, in one file read. The
/// contents let an A2A peer name this ledger snapshot without exposing its path.
pub fn read_existing_snapshot() -> Result<(Vec<Event>, String), Error> {
    let from_env = std::env::var_os(ENV_VAR);
    let origin = origin_of(from_env.as_ref());
    read_existing_snapshot_at(&resolve_path(from_env), origin)
}

fn read_existing_snapshot_at(path: &Path, origin: Origin) -> Result<(Vec<Event>, String), Error> {
    read_if_present(path)?.ok_or_else(|| Error::Missing {
        path: absolute(path),
        origin,
    })
}

fn read_bytes(mut input: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Every event in the file at `path`, or `None` when there is no file.
fn read_if_present(path: &Path) -> Result<Option<(Vec<Event>, String)>, Error> {
    let text = match fs::File::open(path).and_then(read_bytes).and_then(|bytes| {
        String::from_utf8(bytes).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
    }) {
        Ok(text) => text,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    };

    let mut events = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Event>(line) {
            Ok(event) => {
                // Warned per line, with its number, because "which line was that?" is
                // the only question a reader has here — and because a ledger a newer
                // pinki wrote should say so once per surprising line rather than once
                // per file.
                if event.body == EventBody::Unknown {
                    eprintln!(
                        "pinki: warning: {} line {}: unknown event type, skipped — written by a \
                         newer pinki? The fold ignores it (§4); nothing was lost from the file",
                        path.display(),
                        index + 1
                    );
                }
                events.push(event);
            }
            Err(source) => {
                return Err(Error::Malformed {
                    path: path.to_path_buf(),
                    line: index + 1,
                    source,
                })
            }
        }
    }
    Ok(Some((events, text)))
}

/// Append one event to the configured ledger, creating it (and its directory) if this
/// is the first promise anyone has made here.
pub fn append(event: &Event) -> Result<(), Error> {
    append_at(&path(), event)
}

/// Append one event to an explicit path.
pub fn append_at(path: &Path, event: &Event) -> Result<(), Error> {
    let mut line = serde_json::to_string(event).map_err(|source| Error::Encode { source })?;
    line.push('\n');

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| Error::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    let io_error = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)
        .map_err(io_error)?;

    if file.metadata().map_err(io_error)?.len() > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1)).map_err(io_error)?;
        file.read_exact(&mut last).map_err(io_error)?;
        if last[0] != b'\n' {
            // Keep the separator and the event in the same append.
            line.insert(0, '\n');
        }
    }
    file.write_all(line.as_bytes()).map_err(io_error)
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
    fn second_look_sees_completed_line() {
        // A writer finishes between the first EOF and the next read.
        struct Growing(std::vec::IntoIter<u8>, &'static [u8]);
        impl Read for Growing {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if let Some(byte) = self.0.next() {
                    out[0] = byte;
                    return Ok(1);
                }
                self.0 = std::mem::take(&mut self.1).to_vec().into_iter();
                Ok(0)
            }
        }
        let full = serde_json::to_vec(&promise_event("cut")).unwrap();
        let input = Growing(full[..full.len() - 1].to_vec().into_iter(), b"}\n");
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
        let err = append_at(Path::new("/dev/full"), &promise_event("pnk_000001")).unwrap_err();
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
}
