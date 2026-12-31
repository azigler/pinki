//! Integration tests: the real binary, a real ledger file, real exit codes.
//!
//! These drive `CARGO_BIN_EXE_pinki` with [`std::process::Command`] rather than a
//! test-harness crate. That is the same rule Cargo.toml states for the dependency
//! list — the no-network invariant of DESIGN.md §7 is enforced by what this binary is
//! linked against, so the tree stays short enough to read, dev-dependencies included.
//!
//! Every test gets its own ledger under a uniquely named temp directory and passes it
//! through `PINKI_LEDGER` on the child. Tests run in parallel; a shared path would
//! race, and the resulting failures would be intermittent and blamed on the code.
//!
//! Nothing here needs a clock seam. Time-dependent assertions use deadlines that are
//! unambiguous from any plausible `now` — `2020-01-01T00:00:00Z` for definitely
//! overdue, `2099-01-01T00:00:00Z` for definitely not. The exact `now > until`
//! boundary is unit-tested to the second in `src/state.rs`.

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_pinki");

/// Far enough in the past that `now > until` regardless of when this runs.
const PAST: &str = "2020-01-01T00:00:00Z";
/// Far enough in the future that it is not.
const FUTURE: &str = "2099-01-01T00:00:00Z";

/// A scratch ledger that removes itself.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pinki-it-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch dir");
        Scratch { dir }
    }

    /// The ledger path handed to the child. One directory deeper than the scratch
    /// root on purpose: the first `promise` has to create `.pinki/` itself.
    fn ledger(&self) -> PathBuf {
        self.dir.join(".pinki").join("ledger.jsonl")
    }

    /// Every non-empty line currently in the ledger. An absent file is no lines.
    fn lines(&self) -> Vec<String> {
        match fs::read_to_string(self.ledger()) {
            Ok(text) => text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_string)
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// The scratch directory as the child sees it from `getcwd`. Canonical, because a
    /// temp directory reached through a symlink is reported by its real path.
    fn cwd(&self) -> PathBuf {
        fs::canonicalize(&self.dir).expect("canonical scratch dir")
    }

    /// Where `./.pinki/ledger.jsonl` resolves for a child run in the scratch directory.
    fn cwd_ledger(&self) -> PathBuf {
        self.cwd().join(".pinki").join("ledger.jsonl")
    }

    /// Create the ledger as an empty file: a ledger that exists and holds nothing,
    /// which a reader treats differently from one that is not there at all.
    fn touch(&self) {
        fs::create_dir_all(self.dir.join(".pinki")).expect("the ledger's directory");
        fs::write(self.ledger(), "").expect("an empty ledger");
    }

    fn run(&self, args: &[&str]) -> Run {
        self.spawn(args, None, Some(self.ledger().into_os_string()))
    }

    fn feed(&self, args: &[&str], stdin: &str) -> Run {
        self.spawn(args, Some(stdin), Some(self.ledger().into_os_string()))
    }

    /// Run with `PINKI_LEDGER` set to a bare filename. The child already runs in the
    /// scratch directory, so the ledger lands there — and there is no parent directory
    /// for pinki to create.
    fn run_with_bare_ledger(&self, name: &str, args: &[&str]) -> Run {
        self.spawn(args, None, Some(OsString::from(name)))
    }

    /// Run with `PINKI_LEDGER` removed from the child's environment, so pinki falls
    /// back to `./.pinki/ledger.jsonl` — which, from the scratch directory, is
    /// [`Scratch::ledger`].
    fn run_with_ledger_unset(&self, args: &[&str]) -> Run {
        self.spawn(args, None, None)
    }

    fn spawn(&self, args: &[&str], stdin: Option<&str>, ledger: Option<OsString>) -> Run {
        self.spawn_with_node(args, stdin, ledger, None)
    }

    fn spawn_with_node(
        &self,
        args: &[&str],
        stdin: Option<&str>,
        ledger: Option<OsString>,
        node: Option<&str>,
    ) -> Run {
        self.spawn_with_env(args, stdin, ledger, node, None)
    }

    fn run_with_ask_at(&self, args: &[&str], ask_at: &std::ffi::OsStr) -> Run {
        self.spawn_with_env(
            args,
            None,
            Some(self.ledger().into_os_string()),
            None,
            Some(ask_at),
        )
    }

    fn spawn_with_env(
        &self,
        args: &[&str],
        stdin: Option<&str>,
        ledger: Option<OsString>,
        node: Option<&str>,
        ask_at: Option<&std::ffi::OsStr>,
    ) -> Run {
        let mut command = Command::new(BIN);
        match ask_at {
            Some(value) => command.env("PINKI_AMEND_ASK_AT", value),
            None => command.env_remove("PINKI_AMEND_ASK_AT"),
        };
        match node {
            Some(node) => {
                command.env("PINKI_NODE", node);
            }
            None => {
                command.env_remove("PINKI_NODE");
            }
        }
        match &ledger {
            Some(ledger) => command.env("PINKI_LEDGER", ledger),
            None => command.env_remove("PINKI_LEDGER"),
        };
        let mut child = command
            .args(args)
            .current_dir(&self.dir)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn pinki");

        if let Some(text) = stdin {
            // A child that refuses its arguments exits before it ever reads stdin, and
            // the pipe then breaks under this write. That early exit is the behaviour
            // some tests exist to observe (`--meta` beside a record on stdin is refused
            // before the record is read), so a broken pipe here is the child declining
            // the input, not the harness failing — and which side wins the race is the
            // scheduler's call, not the test's (it lost once on CI, never locally).
            match child
                .stdin
                .as_mut()
                .expect("stdin pipe")
                .write_all(text.as_bytes())
            {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(e) => panic!("write stdin: {e}"),
            }
        }

        let output = child.wait_with_output().expect("wait for pinki");
        Run {
            args: args.iter().map(|a| a.to_string()).collect(),
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8(output.stdout).expect("utf-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("utf-8 stderr"),
        }
    }

    /// Make a promise and hand back its id.
    fn promise(&self, text: &str, by: &str, to: &str, until: &str) -> String {
        let run = self.run(&["promise", text, "--by", by, "--to", to, "--until", until]);
        run.expect(0);
        run.id()
    }

    /// Parse an intact ledger. Tests with torn fragments check the raw bytes.
    fn events(&self) -> Vec<serde_json::Map<String, serde_json::Value>> {
        self.lines()
            .iter()
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("not a JSON line ({e}): {line}"))
            })
            .collect()
    }

    /// Rewrite the whole ledger, passing each event through `edit`.
    ///
    /// This is how a test reaches a state the CLI will not produce — a `meta` on an
    /// event some other writer put there, for instance — and it goes through the real
    /// file, so the next command really deserializes what was written.
    fn rewrite(&self, edit: impl Fn(usize, &mut serde_json::Map<String, serde_json::Value>)) {
        let mut out = String::new();
        for (n, mut event) in self.events().into_iter().enumerate() {
            edit(n, &mut event);
            out.push_str(&serde_json::to_string(&event).expect("re-encode the event"));
            out.push('\n');
        }
        fs::write(self.ledger(), out).expect("rewrite the ledger");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Run {
    args: Vec<String>,
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// Assert the exit code, reporting the whole run when it disagrees.
    fn expect(&self, code: i32) -> &Self {
        assert_eq!(
            self.code,
            code,
            "`pinki {}` exited {} (wanted {code})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.args.join(" "),
            self.code,
            self.stdout,
            self.stderr
        );
        self
    }

    fn expect_failure(&self) -> &Self {
        assert_ne!(
            self.code,
            0,
            "`pinki {}` unexpectedly succeeded\n--- stdout ---\n{}",
            self.args.join(" "),
            self.stdout
        );
        self
    }

    /// The id from a mutating verb's `id<TAB>state` line.
    fn id(&self) -> String {
        self.stdout
            .trim()
            .split('\t')
            .next()
            .expect("an id on stdout")
            .to_string()
    }

    /// The state from a mutating verb's `id<TAB>state` line.
    fn state(&self) -> String {
        self.stdout
            .trim()
            .split('\t')
            .nth(1)
            .unwrap_or_else(|| panic!("no state in {:?}", self.stdout))
            .to_string()
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout of `pinki {}` is not JSON ({e}):\n{}",
                self.args.join(" "),
                self.stdout
            )
        })
    }
}

fn is_minted_id(id: &str) -> bool {
    match id.strip_prefix("pnk_") {
        Some(hex) => {
            hex.len() == 6
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }
        None => false,
    }
}

/// The state `ls --json` reports for one id.
fn state_of(scratch: &Scratch, id: &str) -> String {
    let run = scratch.run(&["ls", "--all", "--json"]);
    run.expect(0);
    let rows = run.json();
    for row in rows.as_array().expect("an array") {
        if row["id"] == id {
            return row["state"].as_str().expect("a state string").to_string();
        }
    }
    panic!("{id} is missing from `ls --all --json`:\n{}", run.stdout);
}

// ------------------------------------------------------------------ promise

#[test]
fn promise_creates_the_ledger_and_prints_a_minted_id() {
    let scratch = Scratch::new();
    assert!(!scratch.ledger().exists(), "ledger must not pre-exist");

    let run = scratch.run(&[
        "promise",
        "hand back a reviewed schema",
        "--by",
        "reviewer",
        "--to",
        "author",
        "--until",
        FUTURE,
    ]);
    run.expect(0);

    let id = run.id();
    assert!(is_minted_id(&id), "not a minted id: {id:?}");
    assert_eq!(run.state(), "detached");

    // The parent directory did not exist a moment ago; the first write makes it.
    assert!(scratch.ledger().exists(), "the ledger was not created");

    let lines = scratch.lines();
    assert_eq!(lines.len(), 1, "expected exactly one event: {lines:?}");
    let event: serde_json::Value = serde_json::from_str(&lines[0]).expect("valid JSON line");
    assert_eq!(event["type"], "promise");
    assert_eq!(event["id"], id.as_str());
    assert_eq!(event["promise"], "hand back a reviewed schema");
    assert_eq!(event["by"], "reviewer");
    assert_eq!(event["to"], "author");
    assert!(event.get("on").is_none(), "absent `on` must not be written");
}

#[test]
fn append_supplies_only_a_missing_newline() {
    let first = FIXED_LEDGER.lines().next().unwrap();
    let terminated = format!("{first}\n");
    let second = r#"{"ts":"2020-01-01T00:00:00Z","source":"supplied","type":"promise","id":"b","promise":"second","by":"debtor","to":"creditor","until":"2099-01-01T00:00:00Z"}"#;
    for old in ["", terminated.as_str(), first] {
        let scratch = Scratch::new();
        scratch.touch();
        fs::write(scratch.ledger(), old).unwrap();
        scratch
            .run(&[
                "promise", "second", "--id", "b", "--by", "debtor", "--to", "creditor", "--until",
                FUTURE, "--ts", PAST,
            ])
            .expect(0);
        let prefix = if old.is_empty() { "" } else { &terminated };
        assert_eq!(
            fs::read(scratch.ledger()).unwrap(),
            format!("{prefix}{second}\n").as_bytes()
        );
        assert_eq!(state_of(&scratch, "b"), "detached");
        if !old.is_empty() {
            assert_eq!(state_of(&scratch, "a"), "detached");
        }
    }
}

#[test]
fn until_is_stored_normalized() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "send the draft schema",
        "--by",
        "author",
        "--to",
        "reviewer",
        "--until",
        "2026-09-01T17:00Z",
    ]);
    run.expect(0);

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[0]).expect("valid JSON");
    assert_eq!(event["until"], "2026-09-01T17:00:00Z");
    // §4's examples are second-precision; nanoseconds would be precision pinki has
    // no use for.
    let ts = event["ts"].as_str().expect("a ts");
    assert!(ts.ends_with('Z') && !ts.contains('.'), "ts was {ts:?}");
}

#[test]
fn a_naive_until_is_rejected_and_writes_nothing() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "send the draft schema",
        "--by",
        "author",
        "--to",
        "reviewer",
        "--until",
        "2026-09-01T17:00:00",
    ]);
    run.expect(2);
    assert!(
        run.stderr.contains("offset"),
        "the error should say what was wrong: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("2026-09-01T17:00Z"),
        "the error should show an accepted form: {:?}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "errors never go to stdout");
    assert!(scratch.lines().is_empty(), "nothing may be appended");
}

#[test]
fn a_missing_required_flag_is_a_usage_error() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise",
            "no creditor",
            "--by",
            "author",
            "--until",
            FUTURE,
        ])
        .expect(2);
    assert!(scratch.lines().is_empty());
}

#[test]
fn a_full_record_on_stdin_is_accepted() {
    let scratch = Scratch::new();
    let record = r#"{"promise":"ship it","by":"author","to":"publisher",
                     "until":"2026-09-03T12:00Z","task":"a2a-task-9c1f0e"}"#;
    let run = scratch.feed(&["promise"], record);
    run.expect(0);
    assert!(is_minted_id(&run.id()));

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[0]).expect("valid JSON");
    assert_eq!(event["promise"], "ship it");
    assert_eq!(event["task"], "a2a-task-9c1f0e");
    assert_eq!(event["until"], "2026-09-03T12:00:00Z");
}

#[test]
fn a_stdin_record_without_until_is_rejected() {
    let scratch = Scratch::new();
    let run = scratch.feed(
        &["promise"],
        r#"{"promise":"ship it","by":"author","to":"publisher"}"#,
    );
    run.expect(2);
    assert!(run.stderr.contains("until"), "{:?}", run.stderr);
    assert!(scratch.lines().is_empty());
}

#[test]
fn a_stdin_record_with_an_unknown_key_is_rejected() {
    let scratch = Scratch::new();
    // A typo'd key silently dropped is exactly the failure this tool exists to catch.
    let run = scratch.feed(
        &["promise"],
        r#"{"promise":"ship it","by":"author","to":"publisher","untl":"2026-09-03T12:00Z"}"#,
    );
    run.expect(2);
    assert!(run.stderr.contains("untl"), "{:?}", run.stderr);
    assert!(scratch.lines().is_empty());
}

#[test]
fn promise_with_neither_text_nor_stdin_is_a_usage_error() {
    let scratch = Scratch::new();
    // stdin is /dev/null here — nothing was piped in.
    scratch.run(&["promise"]).expect(2);
    assert!(scratch.lines().is_empty());
}

#[test]
fn an_unknown_antecedent_warns_but_proceeds() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "waits on a ghost",
        "--by",
        "author",
        "--to",
        "reviewer",
        "--until",
        FUTURE,
        "--on",
        "pnk_000000",
    ]);
    // §3: an id the ledger has never heard of has certainly not satisfied, so this is
    // conditional — not an error. Ledgers get joined; half a conversation is normal.
    run.expect(0);
    assert_eq!(run.state(), "conditional");
    assert!(
        run.stderr.contains("pnk_000000"),
        "expected a warning naming the antecedent: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines().len(), 1);
}

#[test]
fn an_explicit_id_is_recorded_instead_of_a_minted_one() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "send the draft schema",
        "--by",
        "author",
        "--to",
        "reviewer",
        "--until",
        FUTURE,
        "--id",
        "pnk_4f3a91",
    ]);
    run.expect(0);
    assert_eq!(run.id(), "pnk_4f3a91");

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[0]).expect("valid JSON");
    assert_eq!(event["id"], "pnk_4f3a91");
}

// --------------------------------------------------------------- foreign ids
//
// §1: an id a caller brings is opaque. These drive the real id space that motivated
// issue #5 — a fleet with ~584 rows keyed `pr-<stamp>-<hash>`, referenced from other
// systems — through every verb that takes an id, because an id that can be declared
// and then not resolved is worse than one that was refused up front.

/// A real-shaped id from the fleet that reported #5. Nothing about it is a pinki id.
const FOREIGN: &str = "pr-20260906203134-225e24cd";

#[test]
fn a_foreign_id_round_trips_through_every_verb_that_takes_one() {
    let scratch = Scratch::new();
    let declared = scratch.run(&[
        "promise",
        "hand back a reviewed schema",
        "--by",
        "reviewer",
        "--to",
        "author",
        "--until",
        FUTURE,
        "--id",
        FOREIGN,
        "--task",
        "a2a-task-9c1f0e",
    ]);
    declared.expect(0);
    assert_eq!(declared.id(), FOREIGN);
    assert_eq!(declared.state(), "detached");

    // On the line, verbatim — pinki neither rewrites nor decorates it. And the line is
    // the same shape as a minted id. §1 gained no `external_id`; the new `source`
    // field describes the timestamp, not the id.
    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[0]).expect("valid JSON");
    assert_eq!(event["id"], FOREIGN);
    let keys: Vec<&str> = event
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    // serde_json sorts an object's keys on the way in, so this is the key *set*; the
    // on-disk field order is asserted by `src/record.rs`'s own round-trip test.
    assert_eq!(
        keys,
        ["by", "id", "promise", "source", "task", "to", "ts", "type", "until"],
        "a supplied id adds no field and removes none"
    );

    // ls, in both forms.
    let table = scratch.run(&["ls"]);
    table.expect(0);
    assert!(table.stdout.contains(FOREIGN), "{:?}", table.stdout);
    let rows = scratch.run(&["ls", "--json"]);
    rows.expect(0);
    let rows = rows.json();
    assert_eq!(rows[0]["id"], FOREIGN);
    assert_eq!(rows[0]["state"], "detached");

    // show, in both forms.
    let shown = scratch.run(&["show", FOREIGN]);
    shown.expect(0);
    assert!(shown.stdout.starts_with(FOREIGN), "{:?}", shown.stdout);
    let detail = scratch.run(&["show", FOREIGN, "--json"]);
    detail.expect(0);
    assert_eq!(detail.json()["id"], FOREIGN);

    // The A2A metadata block carries it unchanged — which is the point of #5's second
    // consequence: two parties join on this key or they do not join at all.
    let block = scratch.run(&["a2a", "task", "--ext", "v0", FOREIGN]);
    block.expect(0);
    let block = block.json();
    let (_, record) = block.as_object().expect("an object").iter().next().unwrap();
    assert_eq!(record["id"], FOREIGN);

    // assess, then resolve. Both name the id, neither re-validates its shape.
    scratch
        .run(&["assess", FOREIGN, "--violated", "--observer", "author"])
        .expect(0);
    let resolved = scratch.run(&[
        "resolve",
        FOREIGN,
        "--satisfied",
        "--evidence",
        "https://example.org/reviews/91",
    ]);
    resolved.expect(0);
    assert_eq!(resolved.state(), "satisfied");
    assert_eq!(state_of(&scratch, FOREIGN), "satisfied");

    // And it is a legal antecedent, so a foreign id joins the graph too.
    let dependent = scratch.run(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
        "--on",
        FOREIGN,
    ]);
    dependent.expect(0);
    assert_eq!(
        dependent.state(),
        "detached",
        "the antecedent is satisfied, so the dependent detaches"
    );
    assert_eq!(
        dependent.stderr, "",
        "a declared antecedent earns no warning: {:?}",
        dependent.stderr
    );
}

#[test]
fn a_foreign_id_declared_twice_is_refused_like_any_other() {
    let scratch = Scratch::new();
    let declare = |text: &str| {
        scratch.run(&[
            "promise", text, "--by", "author", "--to", "reviewer", "--until", FUTURE, "--id",
            FOREIGN,
        ])
    };
    declare("send the draft schema").expect(0);

    let run = declare("send a different schema");
    run.expect(1);
    assert!(
        run.stderr.contains("already declared"),
        "§4's first-declaration-wins guard does not care which id space this came \
         from: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines().len(), 1, "the first declaration stands");
}

#[test]
fn a_supplied_id_that_collides_with_a_minted_one_is_refused() {
    let scratch = Scratch::new();
    // The minted id is random, so the only deterministic way to collide with one is to
    // mint it first and then hand it back. That is also the real case: a caller who
    // read an id out of `ls` and passed it to `--id` by mistake.
    let minted = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    assert!(is_minted_id(&minted));

    let run = scratch.run(&[
        "promise",
        "send a different schema",
        "--by",
        "author",
        "--to",
        "reviewer",
        "--until",
        FUTURE,
        "--id",
        &minted,
    ]);
    run.expect(1);
    assert!(run.stderr.contains("already declared"), "{:?}", run.stderr);
    assert_eq!(scratch.lines().len(), 1);
}

#[test]
fn a_supplied_id_wearing_the_minted_prefix_must_be_a_minted_one() {
    let scratch = Scratch::new();
    // `pnk_` stays reserved so `is_well_formed` keeps meaning "pinki minted this".
    for id in ["pnk_promise", "pnk_4f3a9", "pnk_4F3A91", "pnk_"] {
        let run = scratch.run(&[
            "promise",
            "send the draft schema",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            id,
        ]);
        run.expect(2);
        assert!(
            run.stderr.contains("reserved"),
            "the refusal should name the reservation: {:?}",
            run.stderr
        );
        assert!(
            run.stderr.contains("six lowercase hex digits"),
            "and say what a minted id looks like: {:?}",
            run.stderr
        );
        assert!(scratch.lines().is_empty(), "nothing may be appended: {id}");
    }

    // An id merely near the prefix is nobody's business but the caller's.
    scratch
        .run(&[
            "promise",
            "send the draft schema",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            "pnk-4f3a91",
        ])
        .expect(0);
}

#[test]
fn a_supplied_id_that_is_not_usable_as_a_handle_is_a_usage_error() {
    let scratch = Scratch::new();
    // Blank, whitespace-only, whitespace inside, and a control character. Each is
    // malformed input — exit 2, nothing appended.
    for id in ["", "   ", "two words", "tab\there", "bel\u{7}here"] {
        let run = scratch.run(&[
            "promise",
            "send the draft schema",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            id,
        ]);
        run.expect(2);
        assert!(
            run.stderr.contains("§1"),
            "the refusal cites the rule: {:?}",
            run.stderr
        );
        assert!(
            scratch.lines().is_empty(),
            "nothing may be appended for {id:?}"
        );
    }
}

#[test]
fn a_supplied_id_may_not_hide_an_invisible_character() {
    // §1: an id is a handle you can read, type and compare by eye. A character with
    // the Unicode `Default_Ignorable_Code_Point` property renders as nothing, so two
    // ids that are not equal can be indistinguishable in `ls`, in a terminal, and in
    // a code review — and the id is the key §7's join is made on. Neither
    // `char::is_whitespace` nor `char::is_control` is true of any of them (that is
    // the gap this test exists for), so the property has to be its own rule.
    let scratch = Scratch::new();
    scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = fs::read(scratch.ledger()).expect("a ledger to compare against");

    for (id, what) in [
        ("pr-9\u{200B}1", "U+200B ZERO WIDTH SPACE"),
        ("pr-9\u{FEFF}1", "U+FEFF ZERO WIDTH NO-BREAK SPACE (BOM)"),
        ("pr-9\u{2060}1", "U+2060 WORD JOINER"),
        ("pr-9\u{E0001}1", "U+E0001 LANGUAGE TAG"),
    ] {
        let run = scratch.run(&[
            "promise",
            "send a different schema",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            id,
        ]);
        run.expect(2);
        assert!(
            run.stderr.contains("§1"),
            "the refusal cites the rule for {what}: {:?}",
            run.stderr
        );
        assert!(
            run.stderr.contains("Default_Ignorable_Code_Point"),
            "the refusal names the property for {what}: {:?}",
            run.stderr
        );
        assert_eq!(
            fs::read(scratch.ledger()).expect("the ledger is still there"),
            before,
            "the ledger must be byte-identical after refusing {what}"
        );
    }

    // The positive control, and the reason this is a property rather than a ban on
    // non-ASCII: an id in another script holds nothing invisible and is fine.
    for id in ["υπόσχεση-91", "約束-91", "promesse-91"] {
        let run = scratch.run(&[
            "promise",
            "ship it",
            "--by",
            "author",
            "--to",
            "publisher",
            "--until",
            FUTURE,
            "--id",
            id,
        ]);
        run.expect(0);
        assert_eq!(run.id(), id);
    }
}

#[test]
fn a_supplied_id_is_bounded_at_128_characters() {
    let scratch = Scratch::new();
    let declare = |id: &str| {
        scratch.run(&[
            "promise",
            "send the draft schema",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            id,
        ])
    };

    let over = "x".repeat(129);
    let run = declare(&over);
    run.expect(2);
    assert!(run.stderr.contains("128"), "{:?}", run.stderr);
    assert!(run.stderr.contains("129"), "{:?}", run.stderr);
    assert!(scratch.lines().is_empty(), "nothing may be appended");

    let at_the_bound = "x".repeat(128);
    let run = declare(&at_the_bound);
    run.expect(0);
    assert_eq!(run.id(), at_the_bound);
}

#[test]
fn a_stdin_record_may_carry_a_foreign_id_too() {
    let scratch = Scratch::new();
    // §5: "`pinki promise` reads JSON on stdin like everything else" — so the same id
    // policy, on the same field, by the same code.
    let record = format!(
        r#"{{"id":"{FOREIGN}","promise":"ship it","by":"author","to":"publisher",
             "until":"2026-09-03T12:00Z"}}"#
    );
    let run = scratch.feed(&["promise"], &record);
    run.expect(0);
    assert_eq!(run.id(), FOREIGN);

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[0]).expect("valid JSON");
    assert_eq!(event["id"], FOREIGN);

    // And the refusal arrives the same way on that path.
    let bad = r#"{"id":"pnk_nope","promise":"ship it","by":"author","to":"publisher",
                  "until":"2026-09-03T12:00Z"}"#;
    let run = scratch.feed(&["promise"], bad);
    run.expect(2);
    assert!(run.stderr.contains("reserved"), "{:?}", run.stderr);
    assert_eq!(scratch.lines().len(), 1, "only the good one is on the file");
}

#[test]
fn an_explicit_id_that_is_already_declared_is_refused() {
    let scratch = Scratch::new();
    let declare = |text: &str| {
        scratch.run(&[
            "promise",
            text,
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
            "--id",
            "pnk_4f3a91",
        ])
    };
    declare("send the draft schema").expect(0);

    // §4: ids are stable and the first declaration wins, so the second is refused
    // rather than allowed to move the deadline out from under the first.
    let run = declare("send a different schema");
    run.expect(1);
    assert!(
        run.stderr.contains("already declared"),
        "the error should say the id is spoken for: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines().len(), 1, "the first declaration stands");
}

// -------------------------------------------------------------------- amend

/// Fifteen minutes past `PAST`, so a nudge that lands here is still late.
const PAST_PLUS_15: &str = "2020-01-01T00:15:00Z";

fn january_deadline(day: usize) -> String {
    format!("2099-01-{day:02}T00:00:00Z")
}

/// A promise poised for its third move, with two real amend events.
fn twice_amended(scratch: &Scratch) -> String {
    let id = scratch.promise("hand back the report", "debtor", "creditor", PAST);
    for until in [PAST_PLUS_15, "2020-01-01T00:30:00Z"] {
        scratch.run(&["amend", &id, "--until", until]).expect(0);
    }
    id
}

fn assert_no_amend_advice(run: &Run) {
    assert!(!run.stderr.contains("still wanted"), "{}", run.stderr);
    assert!(
        !run.stderr.contains("a reason is expected"),
        "{}",
        run.stderr
    );
}

#[test]
fn amend_second_move_has_no_advice_and_counts_only_this_ids_amends() {
    let scratch = Scratch::new();
    let other = twice_amended(&scratch);
    let id = scratch.promise("another report", "debtor", "creditor", PAST);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "creditor"])
        .expect(0);
    for until in [PAST_PLUS_15, FUTURE] {
        let run = scratch.run(&["amend", &id, "--until", until]);
        run.expect(0);
        assert_no_amend_advice(&run);
    }
    // Positive control: the same detector finds advice at the third move.
    let third = scratch.run(&["amend", &other, "--until", FUTURE]);
    third.expect(0);
    assert!(third.stderr.contains("still wanted"));
    assert!(third.stderr.contains("a reason is expected"));
}

#[test]
fn amend_three_earlier_dates_without_reasons_are_silent() {
    let scratch = Scratch::new();
    let id = scratch.promise("report", "debtor", "creditor", &january_deadline(4));
    for day in (1..=3).rev() {
        let run = scratch.run(&["amend", &id, "--until", &january_deadline(day)]);
        run.expect(0);
        assert_eq!(run.stderr, "");
    }
}

#[test]
fn amend_three_reason_changes_at_the_same_instant_are_silent() {
    let scratch = Scratch::new();
    let id = scratch.promise("report", "debtor", "creditor", FUTURE);
    for reason in ["review", "revision", "approval"] {
        let run = scratch.run(&["amend", &id, "--until", FUTURE, "--reason", reason]);
        run.expect(0);
        assert_eq!(run.stderr, "");
    }
}

#[test]
fn amend_earlier_after_two_extensions_is_silent() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let run = scratch.run(&["amend", &id, "--until", PAST]);
    run.expect(0);
    assert_eq!(run.stderr, "");
}

#[test]
fn amend_third_extension_counts_from_the_immediately_previous_date() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    scratch.run(&["amend", &id, "--until", PAST]).expect(0);
    let run = scratch.run(&["amend", &id, "--until", PAST_PLUS_15]);
    run.expect(0);
    assert!(run.stderr.contains("third move"), "{}", run.stderr);
    for until in [PAST_PLUS_15, PAST] {
        let run = scratch.run(&["amend", &id, "--until", until]);
        run.expect(0);
        assert_eq!(run.stderr, "");
    }
}

#[test]
fn amend_threshold_one_skips_an_earlier_date() {
    let scratch = Scratch::new();
    let id = scratch.promise("report", "debtor", "creditor", FUTURE);
    let earlier = scratch.run_with_ask_at(&["amend", &id, "--until", PAST], "1".as_ref());
    earlier.expect(0);
    assert_eq!(earlier.stderr, "");
    let later = scratch.run_with_ask_at(&["amend", &id, "--until", FUTURE], "1".as_ref());
    later.expect(0);
    assert!(later.stderr.contains("first move"));
    assert!(later.stderr.contains("a reason is expected"));
}

#[test]
fn amend_skips_both_comparisons_around_an_unreadable_until() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    scratch.rewrite(|index, event| {
        if index == 2 {
            event.insert("until".into(), "unknown".into());
        }
    });
    let run = scratch.run(&["amend", &id, "--until", FUTURE]);
    run.expect(0);
    assert_eq!(run.stderr, "");
    assert_eq!(scratch.events()[3]["until"], FUTURE);
    let next = scratch.run_with_ask_at(
        &["amend", &id, "--until", &january_deadline(2)],
        "2".as_ref(),
    );
    next.expect(0);
    assert!(next.stderr.contains("second move"), "{}", next.stderr);
}

#[test]
fn amend_counts_recorded_until_even_when_within_binds() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    let later = scratch.run_with_ask_at(&["amend", "Y", "--until", FUTURE], "1".as_ref());
    later.expect(0);
    assert!(later.stderr.contains(AMEND_WARNING));
    assert!(later.stderr.contains("first move"));
    let earlier = scratch.run_with_ask_at(
        &["amend", "Y", "--until", "2020-03-01T00:00:00Z"],
        "1".as_ref(),
    );
    earlier.expect(0);
    assert_eq!(earlier.stderr, "");
}

#[cfg(target_os = "linux")]
#[test]
fn amend_succeeds_when_stderr_is_full() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    let output = Command::new(BIN)
        .current_dir(&scratch.dir)
        .env("PINKI_LEDGER", scratch.ledger())
        .env("PINKI_AMEND_ASK_AT", "1")
        .args(["amend", "Y", "--until", FUTURE])
        .stderr(
            fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"Y\toverdue\n");
    let events = scratch.events();
    assert_eq!(events.len(), 4);
    assert_eq!(events[3]["type"], "amend");
    assert_eq!(events[3]["until"], FUTURE);
}

#[test]
fn amend_third_move_with_reason_warns_once_and_keeps_stdout_and_append() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let run = scratch.run(&["amend", &id, "--until", FUTURE, "--reason", "still needed"]);
    run.expect(0);
    assert_eq!(run.stderr, format!("pinki: warning: third move of {id}: is this still wanted? resolve, release or cancel it if not.\n"));
    // report()'s pre-feature contract is exactly id, tab, computed state, newline.
    assert_eq!(run.stdout, format!("{id}\tdetached\n"));
    assert!(!run.stdout.contains("still wanted"));
    assert_eq!(scratch.lines().len(), 4);
    assert_eq!(scratch.events()[3]["until"], FUTURE);
    assert_eq!(
        scratch.run(&["show", &id, "--json"]).expect(0).json()["until"],
        FUTURE
    );
}

#[test]
fn amend_third_move_without_reason_warns_twice_but_still_appends() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let run = scratch.run(&["amend", &id, "--until", FUTURE]);
    run.expect(0);
    assert_eq!(run.stderr, format!("pinki: warning: third move of {id}: is this still wanted? resolve, release or cancel it if not.\npinki: warning: a reason is expected from move 3 on (--reason TEXT).\n"));
    assert_eq!(run.stdout, format!("{id}\tdetached\n"));
    assert_eq!(scratch.lines().len(), 4);
    assert_eq!(scratch.events()[3]["until"], FUTURE);
    assert_eq!(
        scratch.run(&["show", &id, "--json"]).expect(0).json()["until"],
        FUTURE
    );
}

#[test]
fn amend_automated_third_move_is_counted_by_the_later_hand_fourth_move() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let before = fs::read(scratch.ledger()).unwrap();
    let args = ["amend", &id, "--until", FUTURE, "--ts", PAST, "--automated"];
    let automated = scratch.run(&args);
    automated.expect(0);
    assert_no_amend_advice(&automated);
    let automated_ledger = fs::read(scratch.ledger()).unwrap();
    fs::write(scratch.ledger(), &before).unwrap();
    let manual = scratch.run(&args[..args.len() - 1]);
    manual.expect(0);
    assert!(manual.stderr.contains("third move"));
    assert_eq!(automated.stdout, manual.stdout);
    assert_eq!(
        automated_ledger,
        fs::read(scratch.ledger()).unwrap(),
        "--automated writes exactly the same event"
    );
    fs::write(scratch.ledger(), &automated_ledger).unwrap();
    // Opaque provenance may claim automation; it must not affect the count.
    scratch.rewrite(|_, event| {
        event.insert(
            "meta".into(),
            serde_json::json!({"automated": true, "attempt": 99}),
        );
    });
    let fourth = scratch.run(&["amend", &id, "--until", &january_deadline(2)]);
    fourth.expect(0);
    assert_eq!(fourth.stderr, format!("pinki: warning: fourth move of {id}: is this still wanted? resolve, release or cancel it if not.\npinki: warning: a reason is expected from move 3 on (--reason TEXT).\n"));
    assert_eq!(scratch.lines().len(), 5);
}

#[test]
fn amend_threshold_zero_disables_advice_and_two_warns_on_second() {
    let scratch = Scratch::new();
    let id = scratch.promise("report", "debtor", "creditor", PAST);
    for number in 1..=11 {
        let until = january_deadline(number);
        let args = ["amend", &id, "--until", &until];
        let before = fs::read(scratch.ledger()).unwrap();
        let disabled = scratch.run_with_ask_at(&args, "0".as_ref());
        disabled.expect(0);
        assert_no_amend_advice(&disabled);
        fs::write(scratch.ledger(), &before).unwrap();
        let enabled = scratch.run_with_ask_at(&args, "2".as_ref());
        enabled.expect(0);
        if number == 1 {
            assert_no_amend_advice(&enabled);
        } else {
            assert_eq!(enabled.stderr.matches("still wanted").count(), 1);
            assert!(enabled
                .stderr
                .contains("a reason is expected from move 2 on"));
        }
        if number == 2 {
            assert!(enabled.stderr.contains(&format!("second move of {id}")));
        }
        if number == 11 {
            assert!(enabled.stderr.contains(&format!("move 11 of {id}")));
        }
        assert_eq!(scratch.lines().len(), number + 1);
    }
}

#[test]
fn amend_invalid_threshold_is_usage_error_and_appends_nothing_even_if_automated() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let before = fs::read(scratch.ledger()).unwrap();
    for value in [
        "abc",
        "-1",
        "+3",
        "1.5",
        "3 ",
        "１",
        "18446744073709551616",
        " 2",
        "999999999999999999999999999999999",
    ] {
        for flags in [vec![], vec!["--automated"]] {
            let mut args = vec!["amend", &id, "--until", FUTURE];
            args.extend(flags);
            let run = scratch.run_with_ask_at(&args, value.as_ref());
            run.expect(2);
            assert!(run
                .stderr
                .contains("PINKI_AMEND_ASK_AT must contain only ASCII digits fitting u64"));
            assert_no_amend_advice(&run);
            assert_eq!(scratch.lines().len(), 3);
            assert_eq!(fs::read(scratch.ledger()).unwrap(), before);
        }
    }
}

#[test]
fn amend_empty_threshold_defaults_to_three_and_leading_zero_is_three() {
    for value in ["", "03"] {
        let scratch = Scratch::new();
        let id = scratch.promise("report", "debtor", "creditor", PAST);
        for number in 1..=3 {
            let run = scratch.run_with_ask_at(
                &["amend", &id, "--until", &january_deadline(number)],
                value.as_ref(),
            );
            run.expect(0);
            if number < 3 {
                assert_no_amend_advice(&run);
            } else {
                assert!(run
                    .stderr
                    .contains(&format!("pinki: warning: third move of {id}")));
                assert!(run
                    .stderr
                    .contains("pinki: warning: a reason is expected from move 3 on"));
            }
        }
    }
}

#[test]
fn amend_threshold_one_names_first_and_later_fifth_and_tenth_moves() {
    let scratch = Scratch::new();
    let id = scratch.promise("report", "debtor", "creditor", PAST);
    for number in 1..=10 {
        let run = scratch.run_with_ask_at(
            &["amend", &id, "--until", &january_deadline(number)],
            "1".as_ref(),
        );
        run.expect(0);
        if let Some(name) = match number {
            1 => Some("first"),
            5 => Some("fifth"),
            10 => Some("tenth"),
            _ => None,
        } {
            assert!(
                run.stderr
                    .contains(&format!("pinki: warning: {name} move of {id}:")),
                "{}",
                run.stderr
            );
        }
    }
}

#[test]
fn amend_max_u64_threshold_is_valid_and_bad_threshold_beats_unknown_id() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let run = scratch.run_with_ask_at(
        &["amend", &id, "--until", FUTURE],
        "18446744073709551615".as_ref(),
    );
    run.expect(0);
    assert_no_amend_advice(&run);
    let before = fs::read(scratch.ledger()).unwrap();
    let unknown = scratch.run_with_ask_at(&["amend", "unknown", "--until", FUTURE], "bad".as_ref());
    unknown.expect(2);
    assert!(unknown
        .stderr
        .contains("PINKI_AMEND_ASK_AT must contain only ASCII digits fitting u64"));
    assert_eq!(fs::read(scratch.ledger()).unwrap(), before);
}

#[test]
fn amend_help_names_threshold_and_accepted_form() {
    let scratch = Scratch::new();
    let help = scratch.run(&["amend", "--help"]);
    help.expect(0);
    for text in [
        "PINKI_AMEND_ASK_AT",
        "unset or empty: 3",
        "ASCII digits fitting u64",
        "leading zeros",
        "signs",
        "whitespace",
    ] {
        assert!(help.stdout.contains(text), "{}", help.stdout);
    }
}

#[cfg(unix)]
#[test]
fn amend_non_utf8_threshold_is_usage_error_and_appends_nothing() {
    use std::os::unix::ffi::OsStrExt;
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let run = scratch.run_with_ask_at(
        &["amend", &id, "--until", FUTURE],
        std::ffi::OsStr::from_bytes(b"\xff"),
    );
    run.expect(2);
    assert!(run.stderr.contains("PINKI_AMEND_ASK_AT is not valid text"));
    assert_no_amend_advice(&run);
    assert_eq!(scratch.lines().len(), 3);
}

#[test]
fn amend_refused_third_move_has_no_advice_for_wrong_debtor_or_resolved_promise() {
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let wrong = scratch.run(&["amend", &id, "--until", FUTURE, "--by", "creditor"]);
    wrong.expect(1);
    assert!(wrong.stderr.contains("may not amend"));
    assert_no_amend_advice(&wrong);
    assert_eq!(scratch.lines().len(), 3);
    let third = scratch.run(&["amend", &id, "--until", FUTURE]);
    third.expect(0);
    assert!(third
        .stderr
        .contains(&format!("pinki: warning: third move of {id}:")));
    assert_eq!(scratch.lines().len(), 4);
    scratch
        .run(&["resolve", &id, "--cancelled", "--reason", "not needed"])
        .expect(0);
    let resolved = scratch.run(&["amend", &id, "--until", FUTURE]);
    resolved.expect(1);
    assert!(resolved.stderr.contains("already resolved"));
    assert_no_amend_advice(&resolved);
    assert_eq!(scratch.lines().len(), 5);
}

#[cfg(unix)]
#[test]
fn amend_failed_append_has_no_advice_and_does_not_advance_the_ordinal() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let id = twice_amended(&scratch);
    let before = fs::read(scratch.ledger()).unwrap();
    let permissions = fs::metadata(scratch.ledger()).unwrap().permissions();
    fs::set_permissions(scratch.ledger(), fs::Permissions::from_mode(0o444)).unwrap();
    let failed = scratch.run(&["amend", &id, "--until", FUTURE]);
    fs::set_permissions(scratch.ledger(), permissions).unwrap();
    failed.expect(1);
    assert!(
        failed.stderr.contains("Permission denied"),
        "{}",
        failed.stderr
    );
    assert_eq!(fs::read(scratch.ledger()).unwrap(), before);
    assert_no_amend_advice(&failed);
    // Positive control: the writable ledger accepts the same third move and warns.
    let third = scratch.run(&["amend", &id, "--until", FUTURE]);
    third.expect(0);
    assert!(third.stderr.contains(&format!("third move of {id}")));
    assert!(third.stderr.contains("a reason is expected"));
    assert_eq!(scratch.lines().len(), 4);
}

#[test]
fn amend_feature_on_off_leaves_four_amend_read_surfaces_byte_identical() {
    let ledgers = [Scratch::new(), Scratch::new(), Scratch::new()];
    let id = "amend-byte-proof";
    let mut amend_outputs = Vec::new();
    for (scratch, (threshold, automated)) in
        ledgers
            .iter()
            .zip([("3", false), ("0", false), ("3", true)])
    {
        scratch
            .run(&[
                "promise", "report", "--by", "debtor", "--to", "creditor", "--until", PAST, "--id",
                id, "--ts", PAST,
            ])
            .expect(0);
        let mut outputs = Vec::new();
        for number in 1..=4 {
            let until = january_deadline(number);
            let mut args = vec!["amend", id, "--until", &until, "--ts", PAST];
            if automated {
                args.push("--automated");
            }
            let run = scratch.run_with_ask_at(&args, threshold.as_ref());
            run.expect(0);
            if threshold == "3" && !automated && number >= 3 {
                assert!(run.stderr.contains("still wanted"));
                assert!(run.stderr.contains("a reason is expected"));
            } else {
                assert_no_amend_advice(&run);
            }
            outputs.push(run.stdout);
        }
        assert_eq!(
            scratch
                .events()
                .iter()
                .filter(|e| e["type"] == "amend")
                .count(),
            4
        );
        amend_outputs.push(outputs);
    }
    let enabled_bytes = fs::read(ledgers[0].ledger()).unwrap();
    for (index, scratch) in ledgers.iter().enumerate().skip(1) {
        assert_eq!(
            enabled_bytes,
            fs::read(scratch.ledger()).unwrap(),
            "ledger variant {index}"
        );
        assert_eq!(
            amend_outputs[0], amend_outputs[index],
            "amend stdout variant {index}"
        );
    }
    for args in [
        vec!["show", id],
        vec!["show", id, "--json"],
        vec!["ls", "--all"],
        vec!["ls", "--all", "--json"],
        vec!["export", "--now", FUTURE],
        vec!["export", "--format", "jsonl", "--now", FUTURE],
    ] {
        let enabled = ledgers[0].run(&args);
        enabled.expect(0);
        assert!(
            !enabled.stdout.is_empty(),
            "read must produce output: {args:?}"
        );
        for scratch in &ledgers[1..] {
            let other = scratch.run(&args);
            other.expect(0);
            assert_eq!(
                enabled.stdout.as_bytes(),
                other.stdout.as_bytes(),
                "{args:?}"
            );
            assert_eq!(
                enabled.stderr.as_bytes(),
                other.stderr.as_bytes(),
                "{args:?}"
            );
        }
    }
}

/// The escalation ladder from issue #9, end to end.
///
/// A watchdog re-declares the *same* promise on a short clock when it lapses — minting
/// a new id per nudge was considered and rejected, because it leaves a phantom promise
/// behind for every rung. v0.1.0 refused that outright (first declaration wins), so the
/// ladder is what `amend` exists for, and this is its acceptance case:
///
/// ```text
/// declare  until = T
/// amend    until = T + 15m     (nudge 1, same id)
/// amend    until = T + 30m     (nudge 2, same id)
/// resolve
/// ```
#[test]
fn the_escalation_ladder_nudges_one_promise_twice() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);
    assert_eq!(state_of(&scratch, &id), "overdue");

    // Nudge 1. The horizon moves and the state is recomputed against it — still late,
    // because this rung is still in the past.
    let first = scratch.run(&["amend", &id, "--until", PAST_PLUS_15, "--reason", "nudge 1"]);
    first.expect(0);
    assert_eq!(first.state(), "overdue");

    // Nudge 2, onto a horizon that has not passed: the state follows the deadline.
    let second = scratch.run(&["amend", &id, "--until", FUTURE, "--reason", "nudge 2"]);
    second.expect(0);
    assert_eq!(second.state(), "detached");

    // `ls` reports the current horizon, and the state computed against it.
    let rows = scratch.run(&["ls", "--json"]);
    rows.expect(0);
    let listed = rows.json();
    let row = &listed.as_array().expect("an array")[0];
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["until"], FUTURE, "ls shows the horizon as it stands");
    assert_eq!(row["state"], "detached");

    // Nothing was rewritten: one declaration, two amends, and the declaration still
    // says exactly what it said.
    let lines = scratch.lines();
    assert_eq!(lines.len(), 3, "{lines:?}");
    let declaration: serde_json::Value = serde_json::from_str(&lines[0]).expect("valid JSON");
    assert_eq!(declaration["type"], "promise");
    assert_eq!(declaration["until"], PAST);

    let nudge: serde_json::Value = serde_json::from_str(&lines[1]).expect("valid JSON");
    assert_eq!(nudge["type"], "amend");
    assert_eq!(nudge["promise"], id.as_str());
    // §8.2: the debtor's own act, and the default actor.
    assert_eq!(nudge["by"], "watchdog");
    assert_eq!(nudge["until"], PAST_PLUS_15);
    assert_eq!(nudge["reason"], "nudge 1");

    // `show` lists every horizon it has ever had, in order.
    let detail = scratch.run(&["show", &id, "--json"]);
    detail.expect(0);
    let json = detail.json();
    assert_eq!(json["until"], FUTURE);
    let horizons = json["horizons"].as_array().expect("horizons");
    assert_eq!(horizons.len(), 3, "{horizons:?}");
    assert_eq!(horizons[0]["until"], PAST);
    assert!(
        horizons[0].get("reason").is_none(),
        "the declaration needs no excuse: {}",
        horizons[0]
    );
    assert_eq!(horizons[1]["until"], PAST_PLUS_15);
    assert_eq!(horizons[1]["reason"], "nudge 1");
    assert_eq!(horizons[2]["until"], FUTURE);
    assert_eq!(horizons[2]["reason"], "nudge 2");
    for horizon in horizons {
        assert_eq!(horizon["by"], "watchdog");
        assert!(horizon["ts"].is_string());
        // A ladder that carries no provenance is handed back none: `meta` is offered,
        // never manufactured.
        assert!(horizon.get("meta").is_none(), "{horizon}");
    }

    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout.contains(&format!("until        {FUTURE}\n")),
        "{:?}",
        text.stdout
    );
    assert!(text.stdout.contains("horizons\n"), "{:?}", text.stdout);
    assert!(
        text.stdout
            .contains(&format!("  {PAST}  watchdog  (declared)\n")),
        "{:?}",
        text.stdout
    );
    assert!(
        text.stdout
            .contains(&format!("  {PAST_PLUS_15}  watchdog  nudge 1\n")),
        "{:?}",
        text.stdout
    );

    // An amend is not a resolution: the promise is still there to be resolved, and the
    // first resolve still wins.
    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "https://example.org/reports/9",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, &id), "satisfied");

    let second_resolve =
        scratch.run(&["resolve", &id, "--cancelled", "--reason", "changed my mind"]);
    second_resolve.expect(1);
    assert!(
        second_resolve.stderr.contains("already resolved"),
        "{:?}",
        second_resolve.stderr
    );

    // And a rung of the ladder that arrives after the promise ended is refused too:
    // there is no horizon left to move.
    let late_nudge = scratch.run(&["amend", &id, "--until", FUTURE, "--reason", "nudge 3"]);
    late_nudge.expect(1);
    assert!(
        late_nudge.stderr.contains("already resolved"),
        "the error should name the resolution that ended it: {:?}",
        late_nudge.stderr
    );
    assert_eq!(
        scratch.lines().len(),
        4,
        "one promise, two amends, one resolve"
    );
}

#[test]
fn an_amend_by_anyone_but_the_debtor_is_refused() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);
    let before = scratch.lines();

    // §8.2: moving a horizon is the debtor's own act. An observer who thinks the
    // deadline should move is making an assessment, which is a different speech act.
    let run = scratch.run(&["amend", &id, "--until", FUTURE, "--by", "desk"]);
    run.expect(1);
    assert!(
        run.stderr.contains("§8.2"),
        "the error should cite the rule: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("watchdog"),
        "the error should name the debtor who may: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("assess"),
        "the error should point at the verb that does fit: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines(), before, "the ledger must be unchanged");

    // The debtor naming itself is the same command, and it works.
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--by", "watchdog"])
        .expect(0);
    assert_eq!(state_of(&scratch, &id), "detached");
}

#[test]
fn an_amend_with_an_unreadable_until_writes_nothing() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", FUTURE);
    let before = scratch.lines();

    let run = scratch.run(&["amend", &id, "--until", "2026-09-01T17:00:00"]);
    run.expect(2);
    assert!(run.stderr.contains("offset"), "{:?}", run.stderr);
    assert_eq!(scratch.lines(), before);

    // A deadline is required: there is nothing to amend without one.
    scratch.run(&["amend", &id]).expect(2);
    assert_eq!(scratch.lines(), before);

    // Whitespace is not a reason.
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--reason", "   "])
        .expect(2);
    assert_eq!(scratch.lines(), before);
}

/// The forward-compatibility property, through the real reader.
///
/// This is the half that has to be tested against a *file*, not an in-memory `Vec`:
/// the claim is about what a build does when a ledger carries an event type it has
/// never heard of, and that is a deserialization question before it is a fold question.
/// v0.1.0 answers it by refusing the entire file — which is exactly why this version
/// answers it differently, and why the CHANGELOG says so out loud.
#[test]
fn an_event_type_this_build_does_not_know_costs_nothing_else_in_the_ledger() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--reason", "nudge 1"])
        .expect(0);

    // A line a newer pinki might write, appended between events this one understands.
    let mut text = fs::read_to_string(scratch.ledger()).expect("the ledger");
    text.push_str(
        "{\"ts\":\"2026-09-02T09:00:00Z\",\"type\":\"frobnicate\",\"promise\":\"pnk_000000\",\"wat\":1}\n",
    );
    fs::write(scratch.ledger(), &text).expect("write the ledger back");

    let run = scratch.run(&["ls", "--json"]);
    run.expect(0);
    let listed = run.json();
    let rows = listed.as_array().expect("an array");
    assert_eq!(rows.len(), 1, "the promise is still readable: {rows:?}");
    assert_eq!(rows[0]["id"], id.as_str());
    // The events it does know still fold exactly as they did.
    assert_eq!(rows[0]["until"], FUTURE);
    assert_eq!(rows[0]["state"], "detached");

    // Loud, not fatal, and never silent: the warning names the line.
    assert!(
        run.stderr.contains("unknown event type"),
        "the reader must say what it skipped: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("line 3"),
        "the warning should name the line: {:?}",
        run.stderr
    );

    // A line that is not an event at all is still fatal — that rule did not move.
    fs::write(scratch.ledger(), format!("{text}{{not json\n")).expect("write the ledger back");
    scratch.run(&["ls", "--json"]).expect(1);
}

#[test]
fn amending_an_unknown_id_fails_operationally() {
    let scratch = Scratch::new();
    let run = scratch.run(&["amend", "pnk_000000", "--until", FUTURE]);
    run.expect(1);
    assert!(scratch.lines().is_empty());
}

#[test]
fn a_deadline_may_move_earlier_too() {
    let scratch = Scratch::new();
    // Not every move is an extension — pinki has no opinion about the direction, only
    // about the move being visible.
    let id = scratch.promise("hand back the report", "watchdog", "desk", FUTURE);
    let run = scratch.run(&["amend", &id, "--until", PAST, "--reason", "brought forward"]);
    run.expect(0);
    assert_eq!(run.state(), "overdue");
}

#[test]
fn show_has_no_horizons_block_until_a_deadline_moves() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", FUTURE);

    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        !text.stdout.contains("horizons"),
        "a promise nobody amended has one horizon, and a list of one is noise: {:?}",
        text.stdout
    );

    // The JSON field is always there, so a consumer can test it rather than probe.
    let json = scratch.run(&["show", &id, "--json"]);
    json.expect(0);
    let horizons = json.json()["horizons"].as_array().expect("horizons").len();
    assert_eq!(horizons, 1, "the declaration is a horizon");
}

#[test]
fn the_a2a_block_carries_the_horizon_as_it_stands() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--reason", "nudge 1"])
        .expect(0);

    let run = scratch.run(&["a2a", "task", "--ext", "v0", &id]);
    run.expect(0);
    let block = run.json();
    let (_, record) = block.as_object().expect("an object").iter().next().unwrap();
    // A peer computing `now > until` for itself must get the answer this ledger gets —
    // the divergence that filed issue #9 was exactly this, 32 minutes wide.
    assert_eq!(record["until"], FUTURE);
    assert_eq!(record["state"], "detached");
    let mut without_provenance = record.clone();
    without_provenance
        .as_object_mut()
        .unwrap()
        .remove("provenance");
    assert_eq!(
        without_provenance,
        scratch.run(&["show", &id, "--json"]).json()
    );
}

// ------------------------------------------------------------------ resolve

#[test]
fn resolve_satisfied_with_evidence() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    let run = scratch.run(&[
        "resolve",
        &id,
        "--satisfied",
        "--evidence",
        "https://example.org/schemas/draft-3.json",
    ]);
    run.expect(0);
    assert_eq!(run.state(), "satisfied");

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["type"], "resolve");
    assert_eq!(event["as"], "satisfied");
    // §4's "Issued by": the debtor satisfies, and that is the default.
    assert_eq!(event["by"], "author");
    assert_eq!(
        event["evidence"][0],
        "https://example.org/schemas/draft-3.json"
    );
}

#[test]
fn satisfied_without_evidence_leaves_the_ledger_untouched() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();

    let run = scratch.run(&["resolve", &id, "--satisfied"]);
    run.expect_failure();
    assert!(
        run.stderr.contains("evidence"),
        "the error should name the rule: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines(), before, "the ledger must be unchanged");
}

#[test]
fn resolve_note_is_shown_but_never_counts_as_evidence() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();
    let refused = scratch.run(&["resolve", &id, "--satisfied", "--note", "delivered"]);
    refused.expect(2);
    assert!(refused.stderr.contains("--evidence"));
    assert_eq!(scratch.lines(), before);

    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "sha:abc",
            "--note",
            "delivered after review",
        ])
        .expect(0);
    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).unwrap();
    assert_eq!(event["note"], "delivered after review");
    assert_eq!(event["evidence"], serde_json::json!(["sha:abc"]));
    let shown = scratch.run(&["show", &id, "--json"]).json();
    assert_eq!(shown["resolution"]["note"], "delivered after review");
    assert_eq!(
        shown["resolution"]["evidence"],
        serde_json::json!(["sha:abc"])
    );
    let text = scratch.run(&["show", &id]).stdout;
    assert!(text.contains("note       delivered after review"), "{text}");
}

#[test]
fn blank_evidence_leaves_the_ledger_untouched() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();

    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", ""])
        .expect(2);
    assert_eq!(scratch.lines(), before);

    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", "   "])
        .expect(2);
    assert_eq!(scratch.lines(), before);
}

#[test]
fn a_reason_is_refused_with_satisfied_because_a_reason_is_not_evidence() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();

    let run = scratch.run(&[
        "resolve",
        &id,
        "--satisfied",
        "--evidence",
        "https://example.org/x",
        "--reason",
        "it went fine",
    ]);
    run.expect(2);
    assert!(
        run.stderr.contains("--reason is not accepted"),
        "the error should name the rule: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines(), before, "the ledger must be unchanged");
}

#[test]
fn evidence_is_refused_with_released_because_releasing_claims_nothing_was_done() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();

    let run = scratch.run(&[
        "resolve",
        &id,
        "--released",
        "--evidence",
        "https://example.org/x",
    ]);
    run.expect(2);
    assert!(
        run.stderr.contains("--evidence is not accepted"),
        "the error should name the rule: {:?}",
        run.stderr
    );
    assert_eq!(scratch.lines(), before, "the ledger must be unchanged");
}

#[test]
fn a_released_reason_is_recorded_when_one_is_given() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    let run = scratch.run(&["resolve", &id, "--released", "--reason", "no longer needed"]);
    run.expect(0);

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["as"], "released");
    assert_eq!(event["reason"], "no longer needed");
}

#[test]
fn a_blank_released_reason_leaves_the_ledger_untouched() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let before = scratch.lines();

    // Whitespace is not a value: a reason offered and left empty is malformed input,
    // not the same thing as declining to give one.
    scratch
        .run(&["resolve", &id, "--released", "--reason", "   "])
        .expect(2);
    assert_eq!(scratch.lines(), before, "the ledger must be unchanged");
}

#[test]
fn resolve_cancelled_requires_a_reason() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    scratch.run(&["resolve", &id, "--cancelled"]).expect(2);
    assert_eq!(scratch.lines().len(), 1, "nothing appended");

    let run = scratch.run(&[
        "resolve",
        &id,
        "--cancelled",
        "--reason",
        "upstream schema was withdrawn",
    ]);
    run.expect(0);
    assert_eq!(run.state(), "cancelled");

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["as"], "cancelled");
    assert_eq!(event["reason"], "upstream schema was withdrawn");
    assert_eq!(event["by"], "author");
}

#[test]
fn lapsed_checks_the_current_horizon_and_is_terminal_everywhere() {
    let scratch = Scratch::new();
    let id = scratch.promise(
        "deliver before the window shuts",
        "debtor",
        "creditor",
        PAST,
    );
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--by", "debtor"])
        .expect(0);
    let before = scratch.lines();
    let early = scratch.run(&["resolve", &id, "--lapsed", "--by", "observer"]);
    early.expect(1);
    assert!(early.stderr.contains("current horizon"), "{}", early.stderr);
    assert_eq!(scratch.lines(), before);

    scratch
        .run(&["amend", &id, "--until", PAST, "--by", "debtor"])
        .expect(0);
    let run = scratch.run(&["resolve", &id, "--lapsed", "--by", "observer"]);
    run.expect(0);
    assert_eq!(run.state(), "lapsed");
    assert_eq!(scratch.run(&["ls", "--json"]).json(), serde_json::json!([]));
    assert_eq!(
        scratch.run(&["ls", "--open", "--json"]).json(),
        serde_json::json!([])
    );
    assert_eq!(
        scratch.run(&["ls", "--state", "lapsed", "--json"]).json()[0]["id"],
        id
    );
    assert_eq!(
        scratch.run(&["ls", "--all", "--tree", "--json"]).json()[0]["state"],
        "lapsed"
    );
    let detail = scratch.run(&["show", &id, "--json"]).json();
    assert_eq!(detail["state"], "lapsed");
    assert_eq!(detail["resolution"]["as"], "lapsed");
    assert_eq!(detail["resolution"]["by"], "observer");
    assert!(scratch
        .run(&["show", &id])
        .stdout
        .contains("resolution   lapsed"));
    let exported = scratch.run(&["export", "--state", "lapsed"]).json();
    assert_eq!(exported["version"], 1);
    assert_eq!(exported["promises"][0]["state"], "lapsed");
    assert_eq!(exported["promises"][0]["resolution"]["as"], "lapsed");
    let jsonl = scratch.run(&["export", "--format", "jsonl"]).stdout;
    let row: serde_json::Value = serde_json::from_str(jsonl.trim()).unwrap();
    assert_eq!(row, exported["promises"][0]);
    let key = "https://github.com/azigler/pinki/ext/promise/v0/promise";
    assert_eq!(
        scratch.run(&["a2a", "task", "--ext", "v0", &id]).json()[key]["state"],
        "lapsed"
    );

    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "satisfied",
            "--evidence",
            "sha:done",
            "--reason",
            "work was done",
            "--by",
            "stranger",
        ])
        .expect(1);
    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "satisfied",
            "--evidence",
            "sha:done",
            "--reason",
            "work was done",
            "--by",
            "observer",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, &id), "satisfied");
    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "lapsed",
            "--reason",
            "the work was not done",
            "--by",
            "observer",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, &id), "lapsed");
}

#[test]
fn refused_requires_debtor_and_reason_and_is_terminal() {
    let scratch = Scratch::new();
    let id = scratch.promise("write the report", "debtor", "creditor", FUTURE);
    let before = scratch.lines();
    let missing = scratch.run(&["resolve", &id, "--refused", "--by", "debtor"]);
    missing.expect(2);
    assert!(missing.stderr.contains("--reason"));
    let other = scratch.run(&[
        "resolve",
        &id,
        "--refused",
        "--reason",
        "cannot do it",
        "--by",
        "creditor",
    ]);
    other.expect(1);
    assert!(other.stderr.contains("only debtor"), "{}", other.stderr);
    assert_eq!(scratch.lines(), before);
    scratch
        .run(&[
            "resolve",
            &id,
            "--refused",
            "--reason",
            "cannot do it",
            "--by",
            "debtor",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, &id), "refused");
    assert_eq!(
        scratch.run(&["ls", "--open", "--json"]).json(),
        serde_json::json!([])
    );
    assert_eq!(
        scratch.run(&["ls", "--state", "refused", "--json"]).json()[0]["state"],
        "refused"
    );
    assert_eq!(
        scratch.run(&["export", "--state", "refused"]).json()["promises"][0]["resolution"]
            ["reason"],
        "cannot do it"
    );
    let key = "https://github.com/azigler/pinki/ext/promise/v0/promise";
    assert_eq!(
        scratch.run(&["a2a", "task", "--ext", "v0", &id]).json()[key]["state"],
        "refused"
    );
}

#[test]
fn resolve_released_defaults_by_to_the_creditor() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    let run = scratch.run(&["resolve", &id, "--released"]);
    run.expect(0);
    assert_eq!(run.state(), "released");

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["as"], "released");
    // Releasing is the creditor's act (§4), so `to` is the default actor.
    assert_eq!(event["by"], "reviewer");
    assert!(event.get("reason").is_none(), "no reason was given");
}

#[test]
fn an_explicit_by_that_disagrees_is_recorded_not_rejected() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    // §4: pinki "records who claimed what" — it does not verify the actor.
    let run = scratch.run(&[
        "resolve",
        &id,
        "--satisfied",
        "--evidence",
        "https://example.org/x",
        "--by",
        "somebody-else",
    ]);
    run.expect(0);

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["by"], "somebody-else");
}

#[test]
fn the_first_resolve_wins_and_the_second_appends_nothing() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "https://example.org/x",
        ])
        .expect(0);

    let run = scratch.run(&["resolve", &id, "--cancelled", "--reason", "changed my mind"]);
    run.expect(1);
    assert!(
        run.stderr.contains("satisfied"),
        "the error should name the existing resolution: {:?}",
        run.stderr
    );

    let resolves = scratch
        .lines()
        .iter()
        .filter(|line| line.contains(r#""type":"resolve""#))
        .count();
    assert_eq!(resolves, 1, "exactly one resolve event may exist");
}

#[test]
fn correction_relabels_the_live_case_and_preserves_both_events_everywhere() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship kept work", "writer", "reviewer", FUTURE);
    let child = scratch.run(&[
        "promise",
        "review kept work",
        "--id",
        "child",
        "--by",
        "reviewer",
        "--to",
        "writer",
        "--until",
        FUTURE,
        "--on",
        &id,
    ]);
    child.expect(0);
    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "migration mistake",
            "--by",
            "writer",
        ])
        .expect(0);
    let before = scratch.lines();
    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "satisfied",
            "--evidence",
            "sha:kept",
            "--evidence",
            "sha:also-kept",
            "--reason",
            "migration mislabelled kept work",
            "--by",
            "writer",
            "--ts",
            PAST,
            "--meta",
            r#"{"from":"migration"}"#,
        ])
        .expect(0);
    let after = scratch.lines();
    assert_eq!(
        &after[..before.len()],
        before,
        "correction must only append"
    );
    assert_eq!(after.len(), before.len() + 1);
    let correction: serde_json::Value = serde_json::from_str(after.last().unwrap()).unwrap();
    assert_eq!(correction["type"], "correct");
    assert_eq!(correction["source"], "supplied");
    assert_eq!(correction["as"], "satisfied");

    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let detail = show.json();
    assert_eq!(detail["state"], "satisfied");
    assert_eq!(detail["resolution"]["as"], "cancelled");
    assert_eq!(detail["resolution"]["reason"], "migration mistake");
    assert_eq!(detail["resolution"]["by"], "writer");
    assert_eq!(detail["resolution"]["source"], "cli");
    assert_eq!(detail["corrections"][0]["as"], "satisfied");
    assert_eq!(detail["corrections"][0]["by"], "writer");
    assert_eq!(detail["corrections"][0]["ts"], PAST);
    assert_eq!(detail["corrections"][0]["source"], "supplied");
    assert_eq!(
        detail["corrections"][0]["reason"],
        "migration mislabelled kept work"
    );
    assert_eq!(detail["corrections"][0]["evidence"][0], "sha:kept");
    assert_eq!(detail["corrections"][0]["meta"]["from"], "migration");
    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(text.stdout.contains("resolution   cancelled"));
    assert!(text.stdout.contains("corrections\n"));
    assert!(text.stdout.contains("sha:kept"));
    assert!(text.stdout.contains("sha:also-kept"));

    let listed = scratch.run(&["ls", "--all", "--json"]);
    listed.expect(0);
    let rows = listed.json();
    assert_eq!(rows[0]["state"], "satisfied");
    assert_eq!(
        rows[1]["state"], "detached",
        "dependent sees corrected state"
    );
    let tree = scratch.run(&["ls", "--all", "--tree", "--json"]);
    tree.expect(0);
    assert_eq!(tree.json()[0]["state"], "satisfied");
    assert_eq!(tree.json()[0]["children"][0]["state"], "detached");

    let exported = scratch.run(&["export", "--now", EXPORT_NOW]);
    exported.expect(0);
    let document = exported.json();
    let promise = document["promises"]
        .as_array()
        .unwrap()
        .iter()
        .find(|promise| promise["id"] == id)
        .unwrap();
    assert_eq!(document["version"], 1);
    assert_eq!(promise["state"], "satisfied");
    assert_eq!(promise["resolution"]["as"], "cancelled");
    assert_eq!(promise["corrections"][0]["as"], "satisfied");
    assert_eq!(promise["corrections"][0]["source"], "supplied");
    assert_eq!(promise["corrections"][0]["meta"]["from"], "migration");
    let jsonl = scratch.run(&["export", "--format", "jsonl", "--now", EXPORT_NOW]);
    jsonl.expect(0);
    let rows: Vec<serde_json::Value> = jsonl
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows, *document["promises"].as_array().unwrap());
}

#[test]
fn correction_refusals_and_no_op_leave_the_ledger_unchanged() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship work", "writer", "reviewer", FUTURE);
    let unresolved = scratch.lines();
    let run = scratch.run(&[
        "correct",
        &id,
        "--as",
        "cancelled",
        "--reason",
        "wrong",
        "--by",
        "writer",
    ]);
    run.expect(1);
    assert!(run.stderr.contains("unresolved"));
    assert_eq!(scratch.lines(), unresolved);

    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "mistake",
            "--by",
            "writer",
        ])
        .expect(0);
    let resolved = scratch.lines();
    let other = scratch.run(&[
        "correct", &id, "--as", "released", "--reason", "wrong", "--by", "other",
    ]);
    other.expect(1);
    assert!(other.stderr.contains("only `writer`"));
    assert!(other.stderr.contains("§4"));
    assert_eq!(scratch.lines(), resolved);

    let same = scratch.run(&[
        "correct",
        &id,
        "--as",
        "cancelled",
        "--reason",
        "same",
        "--by",
        "writer",
    ]);
    same.expect(0);
    assert!(same.stdout.contains("no-op"));
    assert_eq!(scratch.lines(), resolved);

    let missing_evidence = scratch.run(&[
        "correct",
        &id,
        "--as",
        "satisfied",
        "--reason",
        "kept",
        "--by",
        "writer",
    ]);
    missing_evidence.expect(2);
    assert!(missing_evidence.stderr.contains("--evidence REF"));
    assert_eq!(scratch.lines(), resolved);

    let future = scratch.run(&[
        "correct", &id, "--as", "released", "--reason", "fixed", "--by", "writer", "--ts", FUTURE,
    ]);
    future.expect(2);
    assert!(future.stderr.contains("300 seconds of clock skew"));
    assert_eq!(scratch.lines(), resolved);
}

#[test]
fn fold_ignores_foreign_corrections_and_uses_latest_authorized_log_line() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship work", "writer", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "bad migration",
            "--by",
            "writer",
        ])
        .expect(0);
    let foreign = format!(
        "{{\"ts\":\"{PAST}\",\"type\":\"correct\",\"promise\":\"{id}\",\"as\":\"released\",\"by\":\"other\",\"reason\":\"foreign\"}}\n"
    );
    fs::OpenOptions::new()
        .append(true)
        .open(scratch.ledger())
        .unwrap()
        .write_all(foreign.as_bytes())
        .unwrap();
    assert_eq!(
        scratch.run(&["show", &id, "--json"]).json()["state"],
        "cancelled"
    );
    assert_eq!(
        scratch.run(&["show", &id, "--json"]).json()["corrections"][0]["by"],
        "other"
    );

    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "satisfied",
            "--reason",
            "work shipped",
            "--evidence",
            "sha:done",
            "--by",
            "writer",
            "--ts",
            PAST,
        ])
        .expect(0);
    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "released",
            "--reason",
            "released later",
            "--by",
            "writer",
        ])
        .expect(0);
    let detail = scratch.run(&["show", &id, "--json"]).json();
    assert_eq!(detail["state"], "released");
    assert_eq!(detail["corrections"].as_array().unwrap().len(), 3);
    assert_eq!(detail["corrections"][1]["ts"], PAST);
    assert_eq!(detail["corrections"][2]["as"], "released");
}

#[test]
fn resolving_an_unknown_id_fails_operationally() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "resolve",
        "pnk_000000",
        "--satisfied",
        "--evidence",
        "https://example.org/x",
    ]);
    run.expect(1);
    assert!(scratch.lines().is_empty());
}

// ------------------------------------------------------------------ assess

#[test]
fn an_assessment_is_recorded_and_never_terminal() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", PAST);

    let run = scratch.run(&[
        "assess",
        &id,
        "--violated",
        "--observer",
        "author",
        "--note",
        "nothing shipped, no reason given",
    ]);
    run.expect(0);

    let event: serde_json::Value = serde_json::from_str(&scratch.lines()[1]).expect("valid JSON");
    assert_eq!(event["type"], "assess");
    assert_eq!(event["state"], "violated");
    assert_eq!(event["observer"], "author");
    assert_eq!(event["note"], "nothing shipped, no reason given");

    // §4: "an assessed promise stays exactly as open as it was."
    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    assert_eq!(show.json()["state"], "overdue");
    assert_eq!(show.json()["resolution"], serde_json::Value::Null);
    assert_eq!(
        show.json()["assessments"].as_array().expect("array").len(),
        1
    );
}

#[test]
fn assessing_an_unknown_id_fails_operationally() {
    let scratch = Scratch::new();
    scratch
        .run(&["assess", "pnk_000000", "--violated", "--observer", "author"])
        .expect(1);
}

/// The `ts` of the `n`th assessment `show --json` lists for `id`.
fn assessment_ts(scratch: &Scratch, id: &str, n: usize) -> String {
    let show = scratch.run(&["show", id, "--json"]);
    show.expect(0);
    show.json()["assessments"][n]["ts"]
        .as_str()
        .unwrap_or_else(|| panic!("no assessment {n} in {}", show.stdout))
        .to_string()
}

#[test]
fn the_measured_case_a_refuted_violation_reads_as_pre_resolution_then_superseded() {
    // Issue #1's measured case: declare, go overdue, an observer publishes `violated`,
    // the debtor resolves `satisfied` with evidence — and the judgment must not read as
    // if nothing had answered it.
    let scratch = Scratch::new();
    let id = scratch.promise("ship the schema", "debtor", "creditor", PAST);
    assert_eq!(state_of(&scratch, &id), "overdue");
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--observer",
            "watchdog",
            "--note",
            "horizon passed with no resolve recorded",
        ])
        .expect(0);
    // Give the first line a prior second so the later same-observer retraction
    // exercises superseding, not the one-second write guard.
    scratch.rewrite(|n, event| {
        if n == 1 {
            event.insert("ts".into(), "2026-01-01T00:00:00Z".into());
        }
    });
    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", "sha:9c1f0e"])
        .expect(0);

    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let detail = show.json();
    assert_eq!(detail["state"], "satisfied");
    let first = &detail["assessments"][0];
    assert_eq!(first["after_resolution"], false, "{}", show.stdout);
    assert_eq!(first["superseded_by"], serde_json::Value::Null);
    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout.contains(
            "violated  watchdog  horizon passed with no resolve recorded\n      made     before resolution\n"
        ),
        "{:?}",
        text.stdout
    );

    // The watchdog withdraws its own judgment.
    let prior = assessment_ts(&scratch, &id, 0);
    let original_line = scratch.lines()[1].clone();
    let run = scratch.run(&[
        "assess",
        &id,
        "--retracted",
        "--supersedes",
        &prior,
        "--observer",
        "watchdog",
        "--note",
        "the evidence answers it",
    ]);
    run.expect(0);
    assert_eq!(run.state(), "satisfied");

    // Append-only: the old line is byte-for-byte where it was, and the new one names it.
    let lines = scratch.lines();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1], original_line);
    let event: serde_json::Value = serde_json::from_str(&lines[3]).expect("valid JSON");
    assert_eq!(event["state"], "retracted");
    assert_eq!(event["supersedes"], prior.as_str());

    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let detail = show.json();
    assert_eq!(detail["state"], "satisfied");
    let assessments = detail["assessments"].as_array().expect("assessments");
    assert_eq!(
        assessments.len(),
        2,
        "superseding keeps both: {}",
        show.stdout
    );
    let later = assessments[1]["ts"].as_str().expect("a ts");
    assert_eq!(assessments[0]["state"], "violated");
    assert_eq!(assessments[0]["superseded_by"], later);
    assert_eq!(assessments[0]["after_resolution"], false);
    assert_eq!(assessments[1]["state"], "retracted");
    assert_eq!(assessments[1]["supersedes"], prior.as_str());
    assert_eq!(assessments[1]["superseded_by"], serde_json::Value::Null);
    assert_eq!(assessments[1]["after_resolution"], true);

    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout
            .contains(&format!("      superseded by {later} (retracted)\n")),
        "{:?}",
        text.stdout
    );
    assert!(
        text.stdout.contains(&format!(
            "retracted  watchdog  the evidence answers it\n      made     after resolution\n      replaces {prior}\n"
        )),
        "{:?}",
        text.stdout
    );
}

#[test]
fn another_observers_assessment_cannot_be_superseded() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", PAST);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "watchdog"])
        .expect(0);
    let prior = assessment_ts(&scratch, &id, 0);
    let before = scratch.lines();

    for flag in ["--retracted", "--violated"] {
        let run = scratch.run(&[
            "assess",
            &id,
            flag,
            "--supersedes",
            &prior,
            "--observer",
            "debtor",
        ]);
        run.expect(1);
        assert!(
            run.stderr.contains("is watchdog's, not debtor's")
                && run.stderr.contains("same author only, §3")
                && run.stderr.contains("never erase another's judgment"),
            "the refusal names the rule: {:?}",
            run.stderr
        );
        assert_eq!(scratch.lines(), before, "nothing was appended");
    }

    // Disagreeing is still open to them — as their own speech act, beside it.
    scratch
        .run(&["assess", &id, "--violated", "--observer", "debtor"])
        .expect(0);
    let show = scratch.run(&["show", &id, "--json"]);
    assert_eq!(
        show.json()["assessments"][0]["superseded_by"],
        serde_json::Value::Null
    );
}

#[test]
fn an_assessment_after_the_resolution_is_accepted_and_marked() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", FUTURE);
    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", "sha:abc"])
        .expect(0);

    // Never refused: a post-hoc dispute is a real speech act (§3).
    let run = scratch.run(&[
        "assess",
        &id,
        "--violated",
        "--observer",
        "auditor",
        "--note",
        "the evidence does not show what it claims",
    ]);
    run.expect(0);
    assert_eq!(run.state(), "satisfied");

    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let assessment = &show.json()["assessments"][0];
    assert_eq!(assessment["after_resolution"], true, "{}", show.stdout);
    assert_eq!(assessment["observer"], "auditor");

    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout.contains(
            "violated  auditor  the evidence does not show what it claims\n      made     after resolution\n"
        ),
        "{:?}",
        text.stdout
    );
}

#[test]
fn an_unresolved_promise_marks_nothing() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", PAST);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "watchdog"])
        .expect(0);
    let show = scratch.run(&["show", &id, "--json"]);
    let assessment = &show.json()["assessments"][0];
    assert_eq!(assessment["after_resolution"], false);
    assert_eq!(assessment["superseded_by"], serde_json::Value::Null);
    assert!(assessment.get("supersedes").is_none(), "{}", show.stdout);
    let text = scratch.run(&["show", &id]);
    assert!(
        text.stdout.ends_with("violated  watchdog\n"),
        "{:?}",
        text.stdout
    );
}

#[test]
fn a_retraction_must_name_what_it_retracts() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", PAST);
    let before = scratch.lines();
    let run = scratch.run(&["assess", &id, "--retracted", "--observer", "watchdog"]);
    run.expect(2);
    assert!(
        run.stderr.contains("--retracted requires --supersedes"),
        "{:?}",
        run.stderr
    );
    assert_eq!(scratch.lines(), before);

    // And it is one judgment or the other, never both.
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--retracted",
            "--supersedes",
            "x",
            "--observer",
            "watchdog",
        ])
        .expect(2);
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--supersedes",
            " ",
            "--observer",
            "w",
        ])
        .expect(2);
    assert_eq!(scratch.lines(), before);
}

#[test]
fn a_supersedes_that_names_nothing_of_yours_is_refused_and_says_what_you_have() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", PAST);

    let run = scratch.run(&[
        "assess",
        &id,
        "--retracted",
        "--supersedes",
        "2020-01-01T00:00:00Z",
        "--observer",
        "watchdog",
    ]);
    run.expect(1);
    assert!(
        run.stderr.contains("watchdog has published no assessment"),
        "{:?}",
        run.stderr
    );

    scratch
        .run(&["assess", &id, "--violated", "--observer", "watchdog"])
        .expect(0);
    let mine = assessment_ts(&scratch, &id, 0);
    let run = scratch.run(&[
        "assess",
        &id,
        "--retracted",
        "--supersedes",
        "2020-01-01T00:00:00Z",
        "--observer",
        "watchdog",
    ]);
    run.expect(1);
    assert!(
        run.stderr
            .contains(&format!("watchdog's assessments of `{id}` are at {mine}")),
        "{:?}",
        run.stderr
    );
    assert_eq!(scratch.lines().len(), 2);
}

#[test]
fn an_ambiguous_or_already_superseded_reference_is_refused() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "debtor", "creditor", PAST);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "watchdog"])
        .expect(0);
    // A hand-written duplicate reaches the read-side ambiguity guard.
    let mut lines = scratch.lines();
    lines.push(lines[1].clone());
    fs::write(scratch.ledger(), format!("{}\n", lines.join("\n"))).expect("write ambiguous ledger");
    scratch.rewrite(|n, event| {
        if n > 0 {
            event.insert("ts".into(), "2026-01-01T00:00:00Z".into());
        }
    });
    let run = scratch.run(&[
        "assess",
        &id,
        "--retracted",
        "--supersedes",
        "2026-01-01T00:00:00Z",
        "--observer",
        "watchdog",
    ]);
    run.expect(1);
    assert!(run.stderr.contains("ambiguous"), "{:?}", run.stderr);

    // Make them distinct, correct the first, then try to retract the original.
    scratch.rewrite(|n, event| {
        if n == 2 {
            event.insert("ts".into(), "2026-01-02T00:00:00Z".into());
        }
    });
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--supersedes",
            "2026-01-01T00:00:00Z",
            "--observer",
            "watchdog",
            "--note",
            "corrected: the second rung, not the first",
        ])
        .expect(0);
    let correction = assessment_ts(&scratch, &id, 2);
    let run = scratch.run(&[
        "assess",
        &id,
        "--retracted",
        "--supersedes",
        "2026-01-01T00:00:00Z",
        "--observer",
        "watchdog",
    ]);
    run.expect(1);
    assert!(
        run.stderr
            .contains(&format!("already superseded, by the one at {correction}")),
        "{:?}",
        run.stderr
    );
    let show = scratch.run(&["show", &id, "--json"]);
    let assessments = show.json()["assessments"].clone();
    assert_eq!(assessments[0]["superseded_by"], correction.as_str());
    assert_eq!(assessments[1]["superseded_by"], serde_json::Value::Null);
    assert_eq!(assessments[2]["supersedes"], "2026-01-01T00:00:00Z");
    // A correction is a judgment, not a withdrawal: the text says which.
    let text = scratch.run(&["show", &id]);
    assert!(
        text.stdout
            .contains(&format!("      superseded by {correction} (violated)\n")),
        "{:?}",
        text.stdout
    );
}

// ---------------------------------------------------------------------- ls

#[test]
fn graph_reads_three_levels_in_both_directions_with_folded_states() {
    let scratch = Scratch::new();
    for (id, on) in [
        ("root", None),
        ("middle", Some("root")),
        ("leaf", Some("middle")),
    ] {
        let mut args = vec![
            "promise", id, "--id", id, "--by", "debtor", "--to", "creditor", "--until", FUTURE,
        ];
        if let Some(on) = on {
            args.extend(["--on", on]);
        }
        scratch.run(&args).expect(0);
    }
    scratch
        .run(&[
            "resolve",
            "root",
            "--satisfied",
            "--evidence",
            "https://example.org/root",
        ])
        .expect(0);

    let tree_text = scratch.run(&["ls", "--tree", "--all"]);
    tree_text.expect(0);
    let lines: Vec<&str> = tree_text.stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("root  satisfied"), "{lines:?}");
    assert!(lines[1].starts_with("  middle  detached"), "{lines:?}");
    assert!(lines[2].starts_with("    leaf  conditional"), "{lines:?}");

    let tree = scratch.run(&["ls", "--tree", "--all", "--json"]);
    tree.expect(0);
    let json = tree.json();
    let roots = json.as_array().expect("a forest");
    assert_eq!(roots.len(), 1);
    let root = &roots[0];
    let middle = &root["children"][0];
    let leaf = &middle["children"][0];
    assert_eq!(root["id"], "root");
    assert_eq!(middle["id"], "middle");
    assert_eq!(leaf["id"], "leaf");
    assert_eq!(leaf["children"], serde_json::json!([]));
    for node in [root, middle, leaf] {
        assert_eq!(
            node["state"],
            state_of(&scratch, node["id"].as_str().unwrap())
        );
    }

    let waiter_text = scratch.run(&["show", "root", "--waiters"]);
    waiter_text.expect(0);
    let lines: Vec<&str> = waiter_text.stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("  middle  detached"), "{lines:?}");
    assert!(lines[1].starts_with("    leaf  conditional"), "{lines:?}");
    let waiters = scratch.run(&["show", "root", "--waiters", "--json"]);
    waiters.expect(0);
    let waiters = waiters.json();
    assert_eq!(waiters[0]["id"], "middle");
    assert_eq!(waiters[0]["depth"], 1);
    assert_eq!(waiters[1]["id"], "leaf");
    assert_eq!(waiters[1]["depth"], 2);
    assert_eq!(waiters.as_array().unwrap().len(), 2);
}

#[test]
fn tree_marks_an_unknown_antecedent_as_a_root() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise",
            "first",
            "--id",
            "orphan",
            "--by",
            "debtor",
            "--to",
            "creditor",
            "--until",
            FUTURE,
            "--on",
            "not-in-this-ledger",
        ])
        .expect(0);
    scratch
        .run(&[
            "promise", "second", "--id", "child", "--by", "debtor", "--to", "creditor", "--until",
            FUTURE, "--on", "orphan",
        ])
        .expect(0);

    let text = scratch.run(&["ls", "--tree"]);
    text.expect(0);
    assert!(text
        .stdout
        .lines()
        .next()
        .unwrap()
        .starts_with("orphan  conditional"));
    assert!(text
        .stdout
        .contains("[unknown antecedent: not-in-this-ledger]"));
    assert!(text.stdout.contains("\n  child  conditional"));
    let json = scratch.run(&["ls", "--tree", "--json"]);
    json.expect(0);
    let json = json.json();
    assert_eq!(json[0]["id"], "orphan");
    assert_eq!(json[0]["unknown_antecedent"], "not-in-this-ledger");
    assert_eq!(json[0]["children"][0]["id"], "child");
}

#[test]
fn tree_keeps_a_cycle_that_a_later_declaration_completed() {
    let scratch = Scratch::new();
    for (id, on) in [("first", "second"), ("second", "first")] {
        scratch
            .run(&[
                "promise", id, "--id", id, "--by", "debtor", "--to", "creditor", "--until", FUTURE,
                "--on", on,
            ])
            .expect(0);
    }
    let tree = scratch.run(&["ls", "--tree", "--all", "--json"]);
    tree.expect(0);
    let json = tree.json();
    assert_eq!(json[0]["id"], "first");
    assert_eq!(json[0]["state"], "conditional");
    assert_eq!(json[0]["children"][0]["id"], "second");
    assert_eq!(json[0]["children"][0]["state"], "conditional");
    assert_eq!(json[0]["children"][0]["children"], serde_json::json!([]));
}

#[test]
fn ls_on_an_empty_ledger_is_an_empty_array() {
    let scratch = Scratch::new();
    scratch.touch();
    let run = scratch.run(&["ls", "--json"]);
    run.expect(0);
    assert_eq!(run.stdout.trim(), "[]");
    assert!(
        run.json().as_array().expect("an array").is_empty(),
        "an empty ledger is not an error"
    );
}

#[test]
fn ls_scopes_open_overdue_and_all() {
    let scratch = Scratch::new();
    let late = scratch.promise("ship it", "author", "publisher", PAST);
    let soon = scratch.promise("review it", "reviewer", "author", FUTURE);
    let done = scratch.promise("send it", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &done,
            "--satisfied",
            "--evidence",
            "https://example.org/x",
        ])
        .expect(0);

    let ids = |args: &[&str]| -> Vec<String> {
        let run = scratch.run(args);
        run.expect(0);
        run.json()
            .as_array()
            .expect("an array")
            .iter()
            .map(|row| row["id"].as_str().expect("an id").to_string())
            .collect()
    };

    // Default is --open: conditional + detached + overdue, terminal states excluded.
    let default = ids(&["ls", "--json"]);
    assert_eq!(default, ids(&["ls", "--open", "--json"]));
    assert!(default.contains(&late) && default.contains(&soon));
    assert!(!default.contains(&done), "a satisfied promise is not open");

    assert_eq!(ids(&["ls", "--overdue", "--json"]), vec![late.clone()]);

    let all = ids(&["ls", "--all", "--json"]);
    assert_eq!(all.len(), 3);
    assert!(all.contains(&done));
}

#[test]
fn ls_scope_flags_are_mutually_exclusive() {
    let scratch = Scratch::new();
    scratch.run(&["ls", "--open", "--all"]).expect(2);
}

#[test]
fn ls_filters_by_and_to_orthogonally() {
    let scratch = Scratch::new();
    let mine = scratch.promise("ship it", "author", "publisher", FUTURE);
    let theirs = scratch.promise("review it", "reviewer", "author", FUTURE);

    let ids = |args: &[&str]| -> Vec<String> {
        let run = scratch.run(args);
        run.expect(0);
        run.json()
            .as_array()
            .expect("an array")
            .iter()
            .map(|row| row["id"].as_str().expect("an id").to_string())
            .collect()
    };

    assert_eq!(ids(&["ls", "--by", "author", "--json"]), vec![mine.clone()]);
    assert_eq!(ids(&["ls", "--to", "author", "--json"]), vec![theirs]);
    // Combined with each other and with the state filter.
    assert_eq!(
        ids(&[
            "ls",
            "--all",
            "--by",
            "author",
            "--to",
            "publisher",
            "--json"
        ]),
        vec![mine]
    );
    assert!(ids(&["ls", "--by", "author", "--to", "author", "--json"]).is_empty());
}

#[test]
fn ls_json_rows_carry_the_record_and_the_state() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", PAST);

    let run = scratch.run(&["ls", "--json"]);
    run.expect(0);
    let rows = run.json();
    let row = &rows.as_array().expect("an array")[0];
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["promise"], "ship it");
    assert_eq!(row["by"], "author");
    assert_eq!(row["to"], "publisher");
    assert_eq!(row["until"], PAST);
    assert_eq!(row["state"], "overdue");
}

#[test]
fn ls_human_output_is_plain_ascii_columns() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", FUTURE);

    let run = scratch.run(&["ls"]);
    run.expect(0);
    assert!(
        run.stdout.is_ascii(),
        "the table must stay ASCII — non-ASCII width breaks alignment over SSH: {:?}",
        run.stdout
    );
    assert!(run.stdout.contains(&id));
    assert!(
        run.stdout.contains("author -> publisher"),
        "{:?}",
        run.stdout
    );
    assert!(run.stdout.contains("detached"));
}

#[test]
fn ls_on_an_empty_ledger_says_so_on_stderr() {
    let scratch = Scratch::new();
    scratch.touch();

    let run = scratch.run(&["ls"]);
    // Nobody having promised anything is a legitimate state, not an error — but
    // silence would be ambiguous, so the note goes to stderr and stdout stays empty.
    run.expect(0);
    assert!(run.stdout.is_empty(), "no table for an empty ledger");
    assert!(
        run.stderr.contains("holds no promises"),
        "the note should say the ledger is empty: {:?}",
        run.stderr
    );

    // With the default path, the note names the file absolutely: `./.pinki/…` says
    // nothing about which directory held the empty ledger.
    let unset = scratch.run_with_ledger_unset(&["ls"]);
    unset.expect(0);
    let named = format!(
        "the ledger at {} holds no promises",
        scratch.cwd_ledger().display()
    );
    assert!(
        unset.stderr.contains(&named),
        "the note should name the ledger absolutely: {:?}",
        unset.stderr
    );
    assert!(!unset.stderr.contains("./.pinki"), "{:?}", unset.stderr);
}

#[test]
fn ls_says_how_many_the_ledger_holds_when_a_filter_hides_everything() {
    let scratch = Scratch::new();
    scratch.promise("ship it", "author", "publisher", FUTURE);

    let run = scratch.run(&["ls", "--by", "nobody"]);
    run.expect(0);
    assert!(run.stdout.is_empty(), "no table when nothing matched");
    // An empty ledger and a filter that hid everything must not read alike.
    assert!(
        run.stderr.contains("no promises match"),
        "the note should distinguish a filter from an empty ledger: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("the ledger holds 1"),
        "the note should say how much was hidden: {:?}",
        run.stderr
    );
}

// -------------------------------------------------------------------- show

#[test]
fn show_json_carries_state_resolution_and_assessments() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "https://example.org/schemas/draft-3.json",
            "--evidence",
            "sha:9c1f0e",
        ])
        .expect(0);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "reviewer"])
        .expect(0);

    let run = scratch.run(&["show", &id, "--json"]);
    run.expect(0);
    let detail = run.json();

    assert_eq!(detail["id"], id.as_str());
    assert_eq!(detail["promise"], "send the draft schema");
    assert_eq!(detail["until"], FUTURE);
    assert_eq!(detail["state"], "satisfied");

    let resolution = &detail["resolution"];
    assert_eq!(resolution["as"], "satisfied");
    assert_eq!(resolution["by"], "author");
    assert!(resolution["ts"].is_string());
    assert_eq!(
        resolution["evidence"].as_array().expect("evidence").len(),
        2
    );

    let assessments = detail["assessments"].as_array().expect("assessments");
    assert_eq!(assessments.len(), 1);
    assert_eq!(assessments[0]["state"], "violated");
    assert_eq!(assessments[0]["observer"], "reviewer");
    assert!(assessments[0]["ts"].is_string());
}

#[test]
fn show_reports_no_resolution_as_null() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", FUTURE);
    let run = scratch.run(&["show", &id, "--json"]);
    run.expect(0);
    assert_eq!(run.json()["resolution"], serde_json::Value::Null);
    assert!(run.json()["assessments"]
        .as_array()
        .expect("array")
        .is_empty());
}

#[test]
fn show_json_reports_a_cancelled_resolution_with_its_reason() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "upstream schema was withdrawn",
        ])
        .expect(0);

    let run = scratch.run(&["show", &id, "--json"]);
    run.expect(0);
    let resolution = &run.json()["resolution"];
    assert_eq!(resolution["as"], "cancelled");
    assert_eq!(resolution["by"], "author");
    assert_eq!(resolution["reason"], "upstream schema was withdrawn");
    assert!(
        resolution.get("evidence").is_none(),
        "a cancelled promise was not done, so it points at nothing: {resolution}"
    );
}

#[test]
fn show_json_reports_a_released_resolution_with_its_reason() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&["resolve", &id, "--released", "--reason", "no longer needed"])
        .expect(0);

    let run = scratch.run(&["show", &id, "--json"]);
    run.expect(0);
    let resolution = &run.json()["resolution"];
    assert_eq!(resolution["as"], "released");
    // Releasing is the creditor's act (§4).
    assert_eq!(resolution["by"], "reviewer");
    assert_eq!(resolution["reason"], "no longer needed");
    assert!(
        resolution.get("evidence").is_none(),
        "releasing is not a claim that the work was done: {resolution}"
    );
}

#[test]
fn show_json_omits_the_reason_a_release_did_not_give() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch.run(&["resolve", &id, "--released"]).expect(0);

    let run = scratch.run(&["show", &id, "--json"]);
    run.expect(0);
    let resolution = &run.json()["resolution"];
    assert_eq!(resolution["as"], "released");
    assert!(
        resolution.get("reason").is_none(),
        "a reason is encouraged, not required — an absent one is absent: {resolution}"
    );
}

#[test]
fn show_prints_a_plain_text_block_for_an_unresolved_promise() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        run.stdout.starts_with(&format!("{id}  detached\n")),
        "the id and the computed state head the block: {:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("promise      send the draft schema\n"),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("by           author\n"),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("to           reviewer\n"),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains(&format!("until        {FUTURE}\n")),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("resolution   (unresolved)\n"),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("assessments  (none)\n"),
        "{:?}",
        run.stdout
    );
}

#[test]
fn show_omits_the_antecedent_and_task_lines_when_the_record_has_neither() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        !run.stdout.contains("  on   "),
        "an absent antecedent gets no line: {:?}",
        run.stdout
    );
    assert!(
        !run.stdout.contains("  task "),
        "an absent task gets no line: {:?}",
        run.stdout
    );
}

#[test]
fn show_prints_the_antecedent_and_the_task_when_the_record_has_them() {
    let scratch = Scratch::new();
    let a = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let b_run = scratch.run(&[
        "promise",
        "hand back a review",
        "--by",
        "reviewer",
        "--to",
        "author",
        "--until",
        FUTURE,
        "--on",
        &a,
        "--task",
        "a2a-task-9c1f0e",
    ]);
    b_run.expect(0);

    let run = scratch.run(&["show", &b_run.id()]);
    run.expect(0);
    assert!(
        run.stdout.contains(&format!("on           {a}\n")),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("task         a2a-task-9c1f0e\n"),
        "{:?}",
        run.stdout
    );
}

#[test]
fn show_prints_every_evidence_reference_under_the_resolution() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "https://example.org/schemas/draft-3.json",
            "--evidence",
            "sha:9c1f0e",
        ])
        .expect(0);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        run.stdout.contains("resolution   satisfied at "),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains(" by author\n"),
        "the block names who claimed it: {:?}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("evidence   https://example.org/schemas/draft-3.json\n"),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout.contains("evidence   sha:9c1f0e\n"),
        "every reference gets its own line: {:?}",
        run.stdout
    );
}

#[test]
fn show_prints_the_reason_a_promise_was_cancelled() {
    let scratch = Scratch::new();
    let id = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "upstream schema was withdrawn",
        ])
        .expect(0);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        run.stdout.contains("resolution   cancelled at "),
        "{:?}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("reason     upstream schema was withdrawn\n"),
        "{:?}",
        run.stdout
    );
}

#[test]
fn show_lists_an_assessment_with_its_note() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", PAST);
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--observer",
            "publisher",
            "--note",
            "nothing shipped, no reason given",
        ])
        .expect(0);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        run.stdout.contains("assessments\n"),
        "the heading replaces the (none) line: {:?}",
        run.stdout
    );
    assert!(
        run.stdout
            .contains("violated  publisher  nothing shipped, no reason given\n"),
        "{:?}",
        run.stdout
    );
}

#[test]
fn show_lists_an_assessment_that_carries_no_note() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", PAST);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "publisher"])
        .expect(0);

    let run = scratch.run(&["show", &id]);
    run.expect(0);
    assert!(
        run.stdout.contains("violated  publisher\n"),
        "an absent note leaves the line ending at the observer: {:?}",
        run.stdout
    );
}

#[test]
fn showing_an_unknown_id_fails_operationally() {
    let scratch = Scratch::new();
    scratch.touch();
    let run = scratch.run(&["show", "pnk_000000"]);
    run.expect(1);
    // An empty ledger that exists is a lookup miss, not a missing ledger.
    assert!(run.stderr.contains("nothing in"), "{:?}", run.stderr);
    assert!(!run.stderr.contains("no ledger at"), "{:?}", run.stderr);
}

#[test]
fn showing_an_id_that_could_never_have_been_declared_says_so() {
    let scratch = Scratch::new();
    scratch.touch();
    // `pnk_` is reserved, and this is not a minted id, so no route could have put it
    // in the ledger. That is a typo, not a lookup miss, and the hint says which.
    let run = scratch.run(&["show", "pnk_bogus"]);
    run.expect(1);
    assert!(
        run.stderr.contains("could never have been declared"),
        "{:?}",
        run.stderr
    );
    assert!(run.stderr.contains("reserved"), "{:?}", run.stderr);
}

#[test]
fn showing_an_unknown_foreign_id_is_a_plain_lookup_miss() {
    let scratch = Scratch::new();
    scratch.touch();
    // Since §1 admits a caller's own id, "this does not look like a pinki id" is no
    // longer evidence of anything — `bogus` is a perfectly declarable id, so the only
    // true thing to say is that nothing declares it.
    let run = scratch.run(&["show", "bogus"]);
    run.expect(1);
    assert!(run.stderr.contains("nothing in"), "{:?}", run.stderr);
    assert!(
        !run.stderr.contains("could never"),
        "no hint is owed here: {:?}",
        run.stderr
    );
}

// ------------------------------------------------------------ the ledger file

#[test]
fn a_ledger_path_that_is_a_directory_fails_operationally() {
    let scratch = Scratch::new();
    // Not "missing" — an absent ledger is an empty one. This is a path that exists
    // and cannot be read, which is a real failure and must say so.
    fs::create_dir_all(scratch.ledger()).expect("a directory where the ledger should be");

    let run = scratch.run(&["ls"]);
    run.expect(1);
    assert!(
        run.stderr.contains("ledger.jsonl"),
        "the error should name the file it could not read: {:?}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "errors never go to stdout");
}

#[test]
fn a_bare_ledger_filename_lands_beside_the_working_directory() {
    let scratch = Scratch::new();

    // `PINKI_LEDGER=ledger.jsonl` names a file with no directory component. There is
    // no parent to create, and pinki must not invent one.
    let run = scratch.run_with_bare_ledger(
        "ledger.jsonl",
        &[
            "promise",
            "ship it",
            "--by",
            "author",
            "--to",
            "publisher",
            "--until",
            FUTURE,
        ],
    );
    run.expect(0);

    let written = scratch.dir.join("ledger.jsonl");
    assert!(
        written.exists(),
        "the ledger should be {}",
        written.display()
    );
    assert!(
        !scratch.dir.join(".pinki").exists(),
        "no directory should have been created"
    );
}

// ------------------------------------------------------ a ledger that is not there
//
// Issue #15. The default path is relative to the working directory, so a read from
// the wrong directory used to fold zero events and say "no promises" with exit 0 — a
// false "you owe nothing". A verb that only reads now refuses a missing file, exit 1,
// naming the absolute path it looked at and which rule chose it. A verb that writes
// still reads a missing file as empty, because it is about to create it.

/// Assert `run` is the missing-ledger refusal for `path`, chosen by the rule
/// `because` names, and that nothing reached stdout.
fn assert_missing_ledger(run: &Run, path: &Path, because: &str) {
    run.expect(1);
    assert!(path.is_absolute(), "the test must expect an absolute path");
    assert!(
        run.stdout.is_empty(),
        "a missing ledger prints nothing on stdout, not an empty result: {:?}",
        run.stdout
    );
    assert!(
        run.stderr
            .contains(&format!("no ledger at {}", path.display())),
        "the error should name {} absolutely: {:?}",
        path.display(),
        run.stderr
    );
    assert!(
        run.stderr.contains(because),
        "the error should say {because:?}: {:?}",
        run.stderr
    );
}

/// Every way a read can be pointed at a missing ledger, for one read verb: the
/// default path with `PINKI_LEDGER` unset, an absolute `PINKI_LEDGER`, and a
/// relative one. None of them may create the file.
fn assert_read_refuses_every_missing_ledger(args: &[&str]) {
    let scratch = Scratch::new();

    let unset = scratch.run_with_ledger_unset(args);
    assert_missing_ledger(&unset, &scratch.cwd_ledger(), "PINKI_LEDGER is unset");

    let set = scratch.run(args);
    assert_missing_ledger(
        &set,
        &scratch.ledger(),
        "PINKI_LEDGER names a file that does not exist",
    );

    let relative = scratch.run_with_bare_ledger("elsewhere.jsonl", args);
    assert_missing_ledger(
        &relative,
        &scratch.cwd().join("elsewhere.jsonl"),
        "PINKI_LEDGER names a file that does not exist",
    );

    assert!(
        !scratch.ledger().exists(),
        "a read must not create a ledger"
    );
    assert!(
        !scratch.dir.join(".pinki").exists(),
        "a read must not create the ledger's directory"
    );
    assert!(!scratch.dir.join("elsewhere.jsonl").exists());
}

#[test]
fn ls_on_a_missing_ledger_fails_and_names_the_absolute_path() {
    assert_read_refuses_every_missing_ledger(&["ls"]);
    assert_read_refuses_every_missing_ledger(&["ls", "--all"]);
}

#[test]
fn ls_json_on_a_missing_ledger_fails_rather_than_printing_an_empty_array() {
    assert_read_refuses_every_missing_ledger(&["ls", "--json"]);
}

#[test]
fn show_on_a_missing_ledger_fails_and_names_the_absolute_path() {
    assert_read_refuses_every_missing_ledger(&["show", "pnk_000000"]);
    assert_read_refuses_every_missing_ledger(&["show", "pnk_000000", "--json"]);
}

#[test]
fn export_on_a_missing_ledger_fails_and_names_the_absolute_path() {
    assert_read_refuses_every_missing_ledger(&["export", "--now", EXPORT_NOW]);
    assert_read_refuses_every_missing_ledger(&["export", "--format", "jsonl"]);
}

#[test]
fn a2a_task_on_a_missing_ledger_fails_and_names_the_absolute_path() {
    assert_read_refuses_every_missing_ledger(&["a2a", "task", "--ext", "v0", "pnk_000000"]);
}

#[test]
fn a2a_card_reads_no_ledger_so_a_missing_one_is_not_its_business() {
    let scratch = Scratch::new();
    scratch
        .run_with_ledger_unset(&["a2a", "card", "--ext", "v0"])
        .expect(0);
    assert!(!scratch.ledger().exists());
}

#[test]
fn promise_with_the_ledger_unset_creates_the_default_file_under_the_working_directory() {
    let scratch = Scratch::new();
    assert!(!scratch.ledger().exists(), "ledger must not pre-exist");

    let run = scratch.run_with_ledger_unset(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
    ]);
    run.expect(0);
    let id = run.id();
    assert_eq!(
        scratch.lines().len(),
        1,
        "the first promise creates the file"
    );

    // And the read that was refused a moment ago now finds it.
    let listed = scratch.run_with_ledger_unset(&["ls", "--json"]);
    listed.expect(0);
    assert_eq!(listed.json()[0]["id"], id.as_str());
}

#[test]
fn the_other_writing_verbs_still_read_a_missing_ledger_as_empty() {
    let scratch = Scratch::new();
    // Each needs the prior events to fold, finds none, and says the id is undeclared —
    // the lookup miss it always was, not the read verbs' missing-ledger refusal.
    for args in [
        &["amend", "pnk_000000", "--until", FUTURE][..],
        &["resolve", "pnk_000000", "--satisfied", "--evidence", "x"][..],
        &["assess", "pnk_000000", "--violated", "--observer", "author"][..],
    ] {
        let run = scratch.run_with_ledger_unset(args);
        run.expect(1);
        assert!(run.stderr.contains("nothing in"), "{:?}", run.stderr);
        assert!(!run.stderr.contains("no ledger at"), "{:?}", run.stderr);
    }
    assert!(
        !scratch.ledger().exists(),
        "a refused write appends nothing"
    );
}

// ---------------------------------------------------------------- the graph

#[test]
fn a_dependent_detaches_when_its_antecedent_is_satisfied() {
    let scratch = Scratch::new();
    // DESIGN.md §2's graph, two links of it, end to end.
    let a = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let b_run = scratch.run(&[
        "promise",
        "hand back a review",
        "--by",
        "reviewer",
        "--to",
        "author",
        "--until",
        FUTURE,
        "--on",
        &a,
    ]);
    b_run.expect(0);
    let b = b_run.id();

    assert_eq!(b_run.state(), "conditional");
    assert_eq!(state_of(&scratch, &b), "conditional");

    scratch
        .run(&[
            "resolve",
            &a,
            "--satisfied",
            "--evidence",
            "https://example.org/schemas/draft-3.json",
        ])
        .expect(0);

    // "When X is satisfied, the dependent detaches and the clock that matters starts
    // mattering."
    assert_eq!(state_of(&scratch, &a), "satisfied");
    assert_eq!(state_of(&scratch, &b), "detached");
}

// ----------------------------------------------------------------- a2a purity

const V1_KEY: &str = "https://github.com/azigler/pinki/ext/promise/v1/promises";

#[test]
fn a2a_v0_bytes_match_the_original_card_and_task_shape() {
    let scratch = Scratch::new();
    let card = scratch.run(&["a2a", "card", "--ext", "v0"]);
    card.expect(0);
    assert_eq!(card.stdout, concat!(
        "{\n",
        "  \"capabilities\": {\n",
        "    \"extensions\": [\n",
        "      {\n",
        "        \"uri\": \"https://github.com/azigler/pinki/ext/promise/v0\",\n",
        "        \"description\": \"Promises made by this card's subject: deadline, evidence on satisfaction, reason on abandonment.\",\n",
        "        \"required\": false,\n",
        "        \"params\": {}\n",
        "      }\n",
        "    ]\n",
        "  }\n",
        "}\n",
    ));
    scratch
        .run(&[
            "promise",
            "fixed",
            "--id",
            "fixed",
            "--by",
            "debtor",
            "--to",
            "creditor",
            "--until",
            FUTURE,
            "--ts",
            "2026-08-28T00:00:00Z",
        ])
        .expect(0);
    let digest = Sha256::digest(fs::read(scratch.ledger()).unwrap());
    let task = scratch.run(&[
        "a2a",
        "task",
        "--ext",
        "v0",
        "fixed",
        "--now",
        "2026-09-01T16:05:00Z",
    ]);
    task.expect(0);
    let expected = format!(
        concat!(
            "{{\n",
            "  \"https://github.com/azigler/pinki/ext/promise/v0/promise\": {{\n",
            "    \"id\": \"fixed\",\n",
            "    \"promise\": \"fixed\",\n",
            "    \"by\": \"debtor\",\n",
            "    \"to\": \"creditor\",\n",
            "    \"until\": \"2099-01-01T00:00:00Z\",\n",
            "    \"ts\": \"2026-08-28T00:00:00Z\",\n",
            "    \"source\": \"supplied\",\n",
            "    \"state\": \"detached\",\n",
            "    \"horizons\": [\n",
            "      {{\n",
            "        \"ts\": \"2026-08-28T00:00:00Z\",\n",
            "        \"source\": \"supplied\",\n",
            "        \"until\": \"2099-01-01T00:00:00Z\",\n",
            "        \"by\": \"debtor\"\n",
            "      }}\n",
            "    ],\n",
            "    \"resolution\": null,\n",
            "    \"corrections\": [],\n",
            "    \"assessments\": [],\n",
            "    \"provenance\": {{\n",
            "      \"as_of\": \"2026-09-01T16:05:00Z\",\n",
            "      \"ledger_ref\": \"sha256:{digest:x}\"\n",
            "    }}\n",
            "  }}\n",
            "}}\n",
        ),
        digest = digest
    );
    assert_eq!(task.stdout, expected);
}

#[test]
fn a2a_v1_card_is_the_default() {
    let scratch = Scratch::new();
    let run = scratch.run(&["a2a", "card"]);
    run.expect(0);
    assert_eq!(run.stderr, "");
    let ext = &run.json()["capabilities"]["extensions"][0];
    assert_eq!(
        ext["uri"],
        "https://github.com/azigler/pinki/ext/promise/v1"
    );
    assert_eq!(ext["required"], false);
    assert_eq!(ext["params"], serde_json::json!({}));
}

#[test]
fn a2a_v1_task_carries_ordered_promises_and_addresses() {
    let scratch = Scratch::new();
    let first = scratch.promise("first", "debtor", "creditor", FUTURE);
    let second = scratch.promise("second", "debtor", "creditor", FUTURE);
    let run = scratch.run(&[
        "a2a",
        "task",
        "--node",
        "box",
        "--seat",
        "aaif",
        &second,
        &first,
        "--now",
        "2026-09-01T16:05:00Z",
    ]);
    run.expect(0);
    assert_eq!(run.stderr, "");
    let block = run.json();
    assert_eq!(block.as_object().unwrap().len(), 1);
    let records = block[V1_KEY].as_array().unwrap();
    assert_eq!(records.len(), 2);
    for (record, id) in records.iter().zip([&second, &first]) {
        assert_eq!(record["id"], id.as_str());
        assert_eq!(record["node"], "box");
        assert_eq!(record["qid"], format!("box:aaif:{id}"));
        assert_eq!(record["provenance"]["as_of"], "2026-09-01T16:05:00Z");
        let reference = record["provenance"]["ledger_ref"].as_str().unwrap();
        assert!(reference.starts_with("box:sha256:"));
        assert_eq!(reference.len(), "box:sha256:".len() + 64);
        assert_eq!(record["state"], "detached");
        assert!(record["resolution"].is_null());
        let mut detail = record.clone();
        for field in ["node", "qid", "provenance"] {
            detail.as_object_mut().unwrap().remove(field);
        }
        assert_eq!(detail, scratch.run(&["show", id, "--json"]).json());
    }
    assert_eq!(
        records[0]["provenance"]["ledger_ref"],
        records[1]["provenance"]["ledger_ref"]
    );
}

#[test]
fn a2a_v1_one_id_is_still_an_array() {
    let scratch = Scratch::new();
    let id = scratch.promise("only", "debtor", "creditor", FUTURE);
    let wire = scratch
        .run(&["a2a", "task", "--node", "box", "--seat", "aaif", &id])
        .json();
    assert_eq!(wire[V1_KEY].as_array().unwrap().len(), 1);
    assert_eq!(wire[V1_KEY][0]["id"], id);
}

#[test]
fn a2a_v1_unknown_id_has_no_partial_output() {
    let scratch = Scratch::new();
    let id = scratch.promise("known", "debtor", "creditor", FUTURE);
    let run = scratch.run(&[
        "a2a", "task", "--node", "box", "--seat", "aaif", &id, "missing",
    ]);
    run.expect(1);
    assert!(run.stdout.is_empty());
    assert!(run.stderr.contains("missing"));
}

#[test]
fn a2a_v1_requires_seat_and_valid_address_parts() {
    let scratch = Scratch::new();
    let id = scratch.promise("known", "debtor", "creditor", FUTURE);
    let missing = scratch.run(&["a2a", "task", "--node", "box", &id]);
    missing.expect(2);
    assert!(missing.stdout.is_empty());
    assert!(missing.stderr.contains("--seat"));
    for node in ["bad:node", "bad node", "127.0.0.1", "999.999.999.999"] {
        let run = scratch.run(&["a2a", "task", "--node", node, "--seat", "aaif", &id]);
        run.expect(2);
        assert!(run.stdout.is_empty());
        assert!(run.stderr.contains("node"), "{node}: {}", run.stderr);
    }
    for seat in ["", "bad:seat", "bad seat"] {
        let run = scratch.run(&["a2a", "task", "--node", "box", "--seat", seat, &id]);
        run.expect(2);
        assert!(run.stdout.is_empty());
        assert!(run.stderr.contains("seat"), "{seat}: {}", run.stderr);
    }
}

#[test]
fn a2a_v1_node_uses_env_then_short_hostname() {
    let scratch = Scratch::new();
    let id = scratch.promise("known", "debtor", "creditor", FUTURE);
    let args = ["a2a", "task", "--seat", "aaif", &id];
    let from_env = scratch.spawn_with_node(
        &args,
        None,
        Some(scratch.ledger().into_os_string()),
        Some("envbox"),
    );
    from_env.expect(0);
    assert_eq!(from_env.json()[V1_KEY][0]["node"], "envbox");
    let override_args = ["a2a", "task", "--node", "flagbox", "--seat", "aaif", &id];
    let override_run = scratch.spawn_with_node(
        &override_args,
        None,
        Some(scratch.ledger().into_os_string()),
        Some("envbox"),
    );
    assert_eq!(override_run.json()[V1_KEY][0]["node"], "flagbox");
    let short_host = Command::new("hostname").arg("-s").output().unwrap();
    assert!(short_host.status.success());
    let expected = String::from_utf8(short_host.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let fallback = scratch.run(&args);
    fallback.expect(0);
    assert_eq!(fallback.json()[V1_KEY][0]["node"], expected);
}

#[test]
fn a2a_v1_ledger_reference_changes_after_amend_but_qid_does_not() {
    let scratch = Scratch::new();
    let id = scratch.promise("known", "debtor", "creditor", FUTURE);
    let args = [
        "a2a",
        "task",
        "--node",
        "box",
        "--seat",
        "aaif",
        &id,
        "--now",
        "2026-09-01T16:05:00Z",
    ];
    let before = scratch.run(&args).json();
    scratch
        .run(&["amend", &id, "--until", "2098-01-01T00:00:00Z"])
        .expect(0);
    let after = scratch.run(&args).json();
    assert_eq!(before[V1_KEY][0]["qid"], after[V1_KEY][0]["qid"]);
    assert_ne!(
        before[V1_KEY][0]["provenance"]["ledger_ref"],
        after[V1_KEY][0]["provenance"]["ledger_ref"]
    );
    assert_eq!(after[V1_KEY][0]["until"], "2098-01-01T00:00:00Z");
}

const FIXED_NOW: &str = "2026-09-01T16:05:00Z";

/// `(ledger_ref, record_ref)` for each id, in order, as `a2a task` v1 prints them.
fn v1_refs(scratch: &Scratch, node: &str, ids: &[&str]) -> Vec<(String, String)> {
    let mut args = vec!["a2a", "task", "--node", node, "--seat", "aaif"];
    args.extend_from_slice(ids);
    args.extend_from_slice(&["--now", FIXED_NOW]);
    let run = scratch.run(&args);
    run.expect(0);
    run.json()[V1_KEY]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| {
            let provenance = &record["provenance"];
            (
                provenance["ledger_ref"].as_str().unwrap().to_owned(),
                provenance["record_ref"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn a2a_v1_record_ref_moves_only_with_its_own_promise() {
    let scratch = Scratch::new();
    let a = scratch.promise("a", "debtor", "creditor", FUTURE);
    let b = scratch.promise("b", "debtor", "creditor", FUTURE);
    let before = v1_refs(&scratch, "box", &[&a, &b]);
    for (_, record_ref) in &before {
        assert!(record_ref.starts_with("box:sha256:"));
        assert_eq!(record_ref.len(), "box:sha256:".len() + 64);
    }
    assert_ne!(before[0].1, before[1].1);
    scratch
        .run(&["amend", &a, "--until", "2098-01-01T00:00:00Z"])
        .expect(0);
    let after = v1_refs(&scratch, "box", &[&a, &b]);
    assert_ne!(
        before[0].1, after[0].1,
        "A's own amend moves A's record_ref"
    );
    assert_eq!(before[1].1, after[1].1, "B's record_ref must not move");
    assert_ne!(before[0].0, after[0].0, "the ledger_ref moves for A");
    assert_ne!(before[1].0, after[1].0, "the ledger_ref moves for B too");
    assert_eq!(after[0].0, after[1].0, "one ledger_ref per response");
}

#[test]
fn a2a_v1_record_ref_moves_on_assess_and_on_resolve() {
    let scratch = Scratch::new();
    let a = scratch.promise("a", "debtor", "creditor", FUTURE);
    let b = scratch.promise("b", "debtor", "creditor", FUTURE);
    let start = v1_refs(&scratch, "box", &[&a, &b]);
    scratch
        .run(&["assess", &a, "--violated", "--observer", "creditor"])
        .expect(0);
    let assessed = v1_refs(&scratch, "box", &[&a, &b]);
    assert_ne!(start[0].1, assessed[0].1, "an assessment moves A");
    assert_eq!(start[1].1, assessed[1].1);
    scratch
        .run(&[
            "resolve",
            &a,
            "--satisfied",
            "--evidence",
            "https://example.org/e",
        ])
        .expect(0);
    let resolved = v1_refs(&scratch, "box", &[&a, &b]);
    assert_ne!(assessed[0].1, resolved[0].1, "a resolution moves A");
    assert_eq!(assessed[1].1, resolved[1].1);
}

#[test]
fn a2a_v1_record_ref_follows_the_on_chain_for_state_changing_events_only() {
    let scratch = Scratch::new();
    let a = scratch.promise("a", "debtor", "creditor", FUTURE);
    let b = scratch
        .run(&[
            "promise", "b", "--by", "debtor", "--to", "creditor", "--until", FUTURE, "--on", &a,
        ])
        .id();
    let c = scratch.promise("c", "debtor", "creditor", FUTURE);
    let start = v1_refs(&scratch, "box", &[&a, &b, &c]);
    // An amend or an assessment of the antecedent cannot change B's state.
    scratch
        .run(&["amend", &a, "--until", "2098-01-01T00:00:00Z"])
        .expect(0);
    scratch
        .run(&["assess", &a, "--violated", "--observer", "creditor"])
        .expect(0);
    let side = v1_refs(&scratch, "box", &[&a, &b, &c]);
    assert_ne!(start[0].1, side[0].1);
    assert_eq!(start[1].1, side[1].1);
    // A resolution of the antecedent does: B goes from conditional to expired.
    scratch
        .run(&["resolve", &a, "--cancelled", "--reason", "withdrawn"])
        .expect(0);
    let resolved = v1_refs(&scratch, "box", &[&a, &b, &c]);
    assert_ne!(
        side[1].1, resolved[1].1,
        "the antecedent's resolution moves B"
    );
    assert_eq!(
        start[2].1, resolved[2].1,
        "an unrelated promise never moves"
    );
}

#[test]
fn a2a_v1_same_history_on_two_nodes_gives_different_record_refs() {
    let one = Scratch::new();
    let two = Scratch::new();
    for scratch in [&one, &two] {
        scratch.touch();
        fs::write(scratch.ledger(), FIXED_LEDGER).unwrap();
    }
    let on_box = v1_refs(&one, "box", &["a", "b"]);
    let on_pico = v1_refs(&two, "pico", &["a", "b"]);
    for ((box_ledger, box_record), (pico_ledger, pico_record)) in on_box.iter().zip(&on_pico) {
        assert_ne!(box_record, pico_record);
        assert_ne!(box_ledger, pico_ledger);
        assert_eq!(
            box_record.strip_prefix("box:"),
            pico_record.strip_prefix("pico:")
        );
    }
}

/// Three hand-written lines: A declared, B declared, A amended.
const FIXED_LEDGER: &str = concat!(
    r#"{"ts":"2026-08-28T00:00:00Z","type":"promise","id":"a","promise":"first","by":"debtor","to":"creditor","until":"2099-01-01T00:00:00Z"}"#,
    "\n",
    r#"{"ts":"2026-08-28T00:01:00Z","type":"promise","id":"b","promise":"second","by":"debtor","to":"creditor","until":"2099-01-01T00:00:00Z"}"#,
    "\n",
    r#"{"ts":"2026-08-28T00:02:00Z","type":"amend","promise":"a","by":"debtor","until":"2099-02-01T00:00:00Z"}"#,
    "\n",
);

#[test]
fn a2a_v1_exact_digests_for_a_fixed_ledger() {
    let scratch = Scratch::new();
    scratch.touch();
    fs::write(scratch.ledger(), FIXED_LEDGER).unwrap();
    let refs = v1_refs(&scratch, "box", &["a", "b"]);
    // Pinned from an independent computation: sha256 of the whole file for the
    // ledger_ref; sha256 of lines 1+3 (A) and line 2 (B), each followed by "\n", for
    // the record_ref.
    let ledger = "box:sha256:0b6592970c63073daf0f2309e4d141a2c229510d3597cff221ca7932dc768fef";
    assert_eq!(refs[0].0, ledger);
    assert_eq!(refs[1].0, ledger);
    assert_eq!(
        refs[0].1,
        "box:sha256:3bec76c5da452c169699dc4cfbf5419deeb69bcf6e08fcd80f764eb12ff6c7d4"
    );
    assert_eq!(
        refs[1].1,
        "box:sha256:91fd6bcf4fe13fd424d90b942c663b22e126d3b05de30b3b78a50cce204ee288"
    );
    // The same numbers fall out of the file's own lines.
    let lines: Vec<&str> = FIXED_LEDGER.lines().collect();
    let digest = |picked: &[&str]| {
        let text: String = picked.iter().map(|line| format!("{line}\n")).collect();
        format!("box:sha256:{:x}", Sha256::digest(text.as_bytes()))
    };
    assert_eq!(refs[0].1, digest(&[lines[0], lines[2]]));
    assert_eq!(refs[1].1, digest(&[lines[1]]));
}

#[test]
fn a2a_v0_carries_no_record_ref_and_refuses_node_and_seat() {
    let scratch = Scratch::new();
    scratch.touch();
    fs::write(scratch.ledger(), FIXED_LEDGER).unwrap();
    let v0 = scratch.run(&["a2a", "task", "--ext", "v0", "a", "--now", FIXED_NOW]);
    v0.expect(0);
    assert!(!v0.stdout.contains("record_ref"));
    assert!(v0.stdout.contains(&format!(
        "\"ledger_ref\": \"sha256:{:x}\"",
        Sha256::digest(FIXED_LEDGER.as_bytes())
    )));
    for extra in [["--node", "box"], ["--seat", "aaif"]] {
        let mut args = vec!["a2a", "task", "--ext", "v0", "a"];
        args.extend_from_slice(&extra);
        let run = scratch.run(&args);
        run.expect(2);
        assert!(run.stdout.is_empty());
        assert!(run.stderr.contains("v1"), "{}", run.stderr);
    }
}

#[test]
fn a2a_card_is_json_on_stdout_and_silence_on_stderr() {
    let scratch = Scratch::new();
    let run = scratch.run(&["a2a", "card", "--ext", "v0"]);
    run.expect(0);
    assert_eq!(run.stderr, "", "the a2a verbs write nothing to stderr");

    let card = run.json();
    let extensions = card["capabilities"]["extensions"]
        .as_array()
        .expect("one extensions array");
    assert_eq!(extensions.len(), 1);
    assert_eq!(
        extensions[0]["uri"],
        "https://github.com/azigler/pinki/ext/promise/v0"
    );
    // A2A-EXTENSION.md §Surface 1: `required` is false, always.
    assert_eq!(extensions[0]["required"], serde_json::json!(false));
    assert_eq!(extensions[0]["params"], serde_json::json!({}));
    assert!(extensions[0]["description"].is_string());
}

#[test]
fn a2a_task_emits_the_metadata_block_for_one_promise() {
    let scratch = Scratch::new();
    let a = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let b_run = scratch.run(&[
        "promise",
        "hand back a review",
        "--by",
        "reviewer",
        "--to",
        "author",
        "--until",
        FUTURE,
        "--on",
        &a,
        "--task",
        "a2a-task-9c1f0e",
    ]);
    b_run.expect(0);
    let b = b_run.id();

    let run = scratch.run(&["a2a", "task", "--ext", "v0", &b]);
    run.expect(0);
    assert_eq!(run.stderr, "", "the a2a verbs write nothing to stderr");

    let block = run.json();
    let object = block.as_object().expect("an object");
    assert_eq!(object.len(), 1, "one key, one value");
    let (key, record) = object.iter().next().expect("the one key");
    assert_eq!(
        key,
        "https://github.com/azigler/pinki/ext/promise/v0/promise"
    );

    // The declaration stays at the old path. The rest is the show read model.
    assert_eq!(record["id"], b.as_str());
    assert_eq!(record["promise"], "hand back a review");
    assert_eq!(record["by"], "reviewer");
    assert_eq!(record["to"], "author");
    assert_eq!(record["on"], a.as_str());
    assert_eq!(record["until"], FUTURE);
    assert_eq!(record["task"], "a2a-task-9c1f0e");
    assert_eq!(record["state"], "conditional");
    assert!(record["resolution"].is_null());
    assert_eq!(record["assessments"], serde_json::json!([]));
    let provenance = &record["provenance"];
    assert!(provenance["as_of"].as_str().unwrap().ends_with('Z'));
    assert!(provenance["ledger_ref"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert!(!run.stdout.contains(&scratch.ledger().display().to_string()));
    assert!(block.get("status").is_none(), "no A2A Task.status");
    assert!(block.get("TaskStatus").is_none(), "no A2A TaskStatus");
    let mut without_provenance = record.clone();
    without_provenance
        .as_object_mut()
        .unwrap()
        .remove("provenance");
    assert_eq!(
        without_provenance,
        scratch.run(&["show", &b, "--json"]).json()
    );
}

#[test]
fn a2a_task_carries_corrected_state_and_correction_history() {
    let scratch = Scratch::new();
    let id = scratch.promise("deliver the report", "writer", "reader", FUTURE);
    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "reported in error",
            "--by",
            "writer",
        ])
        .expect(0);
    scratch
        .run(&[
            "correct",
            &id,
            "--as",
            "satisfied",
            "--evidence",
            "sha:delivered",
            "--reason",
            "report was delivered",
            "--by",
            "writer",
        ])
        .expect(0);

    let block = scratch.run(&["a2a", "task", "--ext", "v0", &id]);
    block.expect(0);
    let record = &block.json()["https://github.com/azigler/pinki/ext/promise/v0/promise"];
    assert_eq!(record["state"], "satisfied");
    assert_eq!(record["resolution"]["as"], "cancelled");
    let corrections = record["corrections"].as_array().unwrap();
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0]["as"], "satisfied");
    assert_eq!(corrections[0]["reason"], "report was delivered");
    assert_eq!(
        corrections[0]["evidence"],
        serde_json::json!(["sha:delivered"])
    );
}

#[test]
fn a2a_task_now_fixes_the_read_instant_and_copied_ledger_reference() {
    let scratch = Scratch::new();
    let id = scratch.promise("send review", "reviewer", "author", PAST);
    let args = [
        "a2a",
        "task",
        "--ext",
        "v0",
        &id,
        "--now",
        "2026-09-01T16:05:00Z",
    ];
    let first = scratch.run(&args);
    first.expect(0);
    assert_eq!(first.stdout, scratch.run(&args).stdout);
    let key = "https://github.com/azigler/pinki/ext/promise/v0/promise";
    let value = &first.json()[key];
    assert_eq!(value["state"], "overdue");
    assert_eq!(value["provenance"]["as_of"], "2026-09-01T16:05:00Z");
    let reference = value["provenance"]["ledger_ref"].as_str().unwrap();
    assert_eq!(reference.len(), "sha256:".len() + 64);

    let copy = Scratch::new();
    fs::create_dir_all(copy.ledger().parent().unwrap()).unwrap();
    fs::copy(scratch.ledger(), copy.ledger()).unwrap();
    assert_eq!(first.stdout, copy.run(&args).stdout);

    // Even ignored bytes belong to the snapshot identity.
    writeln!(fs::OpenOptions::new()
        .append(true)
        .open(scratch.ledger())
        .unwrap())
    .unwrap();
    let after_blank_line = scratch.run(&args).json();
    assert_eq!(after_blank_line[key]["state"], "overdue");
    assert_ne!(after_blank_line[key]["provenance"]["ledger_ref"], reference);

    scratch
        .run(&["assess", &id, "--violated", "--observer", "author"])
        .expect(0);
    let changed = scratch.run(&args).json();
    assert_ne!(
        changed[key]["provenance"]["ledger_ref"],
        after_blank_line[key]["provenance"]["ledger_ref"]
    );
    assert_eq!(changed[key]["provenance"]["as_of"], "2026-09-01T16:05:00Z");
    assert_eq!(
        scratch
            .run(&["a2a", "task", "--ext", "v0", &id, "--now", "bad"])
            .code,
        2
    );
}

#[test]
fn a2a_task_distinguishes_satisfied_from_open_and_carries_assessment_history() {
    let scratch = Scratch::new();
    let open = scratch.promise("still open", "debtor", "creditor", FUTURE);
    scratch
        .run(&[
            "promise",
            "delivered",
            "--id",
            "delivered",
            "--by",
            "debtor",
            "--to",
            "creditor",
            "--until",
            FUTURE,
            "--ts",
            "2026-08-28T00:00:00Z",
        ])
        .expect(0);
    scratch
        .run(&[
            "assess",
            "delivered",
            "--violated",
            "--observer",
            "creditor",
            "--ts",
            "2026-08-29T00:00:00Z",
        ])
        .expect(0);
    scratch
        .run(&[
            "resolve",
            "delivered",
            "--satisfied",
            "--evidence",
            "sha:abc",
            "--ts",
            "2026-08-30T00:00:00Z",
        ])
        .expect(0);
    scratch
        .run(&[
            "assess",
            "delivered",
            "--retracted",
            "--observer",
            "creditor",
            "--supersedes",
            "2026-08-29T00:00:00Z",
            "--ts",
            "2026-08-31T00:00:00Z",
        ])
        .expect(0);

    let key = "https://github.com/azigler/pinki/ext/promise/v0/promise";
    let open_wire = scratch.run(&["a2a", "task", "--ext", "v0", &open]).json();
    let satisfied_wire = scratch
        .run(&["a2a", "task", "--ext", "v0", "delivered"])
        .json();
    let open_detail = &open_wire[key];
    let satisfied = &satisfied_wire[key];
    assert_ne!(open_detail["state"], satisfied["state"]);
    assert!(open_detail["resolution"].is_null());
    assert_eq!(satisfied["state"], "satisfied");
    assert_eq!(satisfied["source"], "supplied");
    assert_eq!(satisfied["resolution"]["as"], "satisfied");
    assert_eq!(satisfied["resolution"]["source"], "supplied");
    assert_eq!(
        satisfied["resolution"]["evidence"],
        serde_json::json!(["sha:abc"])
    );
    let assessments = satisfied["assessments"].as_array().unwrap();
    assert_eq!(assessments[0]["source"], "supplied");
    assert_eq!(assessments[0]["superseded_by"], "2026-08-31T00:00:00Z");
    assert_eq!(assessments[0]["after_resolution"], false);
    assert_eq!(assessments[1]["supersedes"], "2026-08-29T00:00:00Z");
    assert_eq!(assessments[1]["after_resolution"], true);
    let mut without_provenance = satisfied.clone();
    without_provenance
        .as_object_mut()
        .unwrap()
        .remove("provenance");
    let mut shown = scratch.run(&["show", "delivered", "--json"]).json();
    assert_eq!(
        shown.as_object_mut().unwrap().remove("on_time"),
        Some(serde_json::json!(true))
    );
    assert_eq!(without_provenance, shown);
}

#[test]
fn a2a_task_for_an_unknown_id_fails_operationally() {
    let scratch = Scratch::new();
    scratch.touch();
    let run = scratch.run(&["a2a", "task", "--ext", "v0", "pnk_000000"]);
    run.expect(1);
    assert!(run.stdout.is_empty(), "no half-written JSON on failure");
    // An empty ledger that exists is a lookup miss, not a missing ledger.
    assert!(run.stderr.contains("nothing in"), "{:?}", run.stderr);
    assert!(!run.stderr.contains("no ledger at"), "{:?}", run.stderr);
}

// -------------------------------------------------------------------- meta
//
// §1's one open door: an opaque object pinki carries and never reads. These drive the
// real binary against a real file, because the property being claimed is about what
// survives a write and a read — which a test that never leaves memory cannot see.

/// Provenance shaped like something a real adopter would carry, written with its keys
/// already in sorted order so a byte-for-byte claim is a claim about bytes.
const META: &str = r#"{"attempt":2,"by":"scheduler","policy":{"escalate":["t-24h","t-2h"],"kind":"nudge"},"session":"s-91"}"#;

/// The `meta` a surface reported, re-encoded compactly so two surfaces can be compared
/// byte for byte regardless of how each one printed it.
fn meta_bytes(value: &serde_json::Value) -> String {
    serde_json::to_string(&value["meta"]).expect("re-encode meta")
}

/// The same value with every `meta` key removed, however deep it sits.
///
/// This is what makes "the fold ignores `meta`" checkable against a whole read surface
/// rather than against the four states alone: strip the provenance back off a `show
/// --json` taken over a ledger with `meta` on every line, and what is left has to be
/// byte-identical to the one taken before any of it was there.
fn without_meta(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(fields) => serde_json::Value::Object(
            fields
                .iter()
                .filter(|(key, _)| key.as_str() != "meta")
                .map(|(key, value)| (key.clone(), without_meta(value)))
                .collect(),
        ),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(without_meta).collect())
        }
        other => other.clone(),
    }
}

#[test]
fn meta_from_the_flag_rides_the_promise_line_verbatim() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
        "--meta",
        META,
    ]);
    run.expect(0);

    let event = &scratch.events()[0];
    assert_eq!(
        serde_json::to_string(&event["meta"]).unwrap(),
        META,
        "meta must land on the line exactly as it was given"
    );
    // And it is last on the line, after the seven arithmetic fields.
    assert!(scratch.lines()[0].ends_with(&format!(r#""meta":{META}}}"#)));
}

#[test]
fn meta_from_a_stdin_record_rides_the_promise_line_verbatim() {
    let scratch = Scratch::new();
    // The integration seam issue #6 is about: an existing obligation row, piped in
    // whole, with its provenance still attached.
    let record = format!(
        r#"{{"promise":"ship it","by":"author","to":"publisher","until":"{FUTURE}","meta":{META}}}"#
    );
    let run = scratch.feed(&["promise"], &record);
    run.expect(0);

    let event = &scratch.events()[0];
    assert_eq!(serde_json::to_string(&event["meta"]).unwrap(), META);
}

#[test]
fn a_promise_with_no_meta_writes_no_meta_key() {
    let scratch = Scratch::new();
    scratch.promise("ship it", "author", "publisher", FUTURE);
    let line = &scratch.lines()[0];
    assert!(
        !line.contains("meta"),
        "an absent meta is absent, not an empty object: {line}"
    );

    let show = scratch.run(&["show", scratch.events()[0]["id"].as_str().unwrap()]);
    show.expect(0);
    assert!(
        !show.stdout.contains("meta"),
        "and the human block has no meta line: {:?}",
        show.stdout
    );
}

#[test]
fn meta_that_is_not_an_object_is_refused_and_the_ledger_is_byte_identical() {
    let scratch = Scratch::new();
    scratch.promise("something first", "author", "publisher", FUTURE);
    let before = fs::read(scratch.ledger()).expect("read the ledger");

    for bad in ["null", "true", "3", r#""a string""#, r#"[{"by":"x"}]"#] {
        let run = scratch.run(&[
            "promise",
            "ship it",
            "--by",
            "author",
            "--to",
            "publisher",
            "--until",
            FUTURE,
            "--meta",
            bad,
        ]);
        run.expect(2);
        assert!(run.stderr.contains("§1"), "{bad}: {:?}", run.stderr);
        assert!(run.stdout.is_empty(), "errors never go to stdout");
        assert_eq!(
            fs::read(scratch.ledger()).expect("read the ledger"),
            before,
            "the ledger must be byte-identical after refusing {bad}"
        );
    }

    // The same rule, in the same words, on the stdin path.
    let record = format!(
        r#"{{"promise":"ship it","by":"author","to":"publisher","until":"{FUTURE}","meta":[1,2]}}"#
    );
    let run = scratch.feed(&["promise"], &record);
    run.expect(2);
    assert!(run.stderr.contains("an array"), "{:?}", run.stderr);
    assert_eq!(fs::read(scratch.ledger()).expect("read"), before);

    // And an empty object, which is meta offered and left blank.
    let run = scratch.run(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
        "--meta",
        "{}",
    ]);
    run.expect(2);
    assert!(run.stderr.contains("empty object"), "{:?}", run.stderr);
    assert_eq!(fs::read(scratch.ledger()).expect("read"), before);
}

#[test]
fn meta_is_validated_before_the_ledger_is_touched_at_all() {
    let scratch = Scratch::new();
    assert!(!scratch.ledger().exists());

    // No ledger file yet: a malformed meta must still be refused, and must not bring
    // the file into existence on its way to failing.
    scratch
        .run(&[
            "promise",
            "ship it",
            "--by",
            "author",
            "--to",
            "publisher",
            "--until",
            FUTURE,
            "--meta",
            "not json at all",
        ])
        .expect(2);
    assert!(
        !scratch.ledger().exists(),
        "validation precedes I/O — nothing should have been created"
    );
}

#[test]
fn meta_over_the_cap_is_refused_and_just_under_it_is_not() {
    let scratch = Scratch::new();
    let before = scratch.lines();

    let promise_with = |meta: &str| {
        scratch.run(&[
            "promise",
            "ship it",
            "--by",
            "author",
            "--to",
            "publisher",
            "--until",
            FUTURE,
            "--meta",
            meta,
        ])
    };

    // 8 KiB is the cap; `{"pad":"…"}` costs 11 bytes around the padding.
    let over = format!(r#"{{"pad":"{}"}}"#, "x".repeat(8 * 1024));
    let run = promise_with(&over);
    run.expect(2);
    assert!(run.stderr.contains("8192"), "{:?}", run.stderr);
    assert_eq!(scratch.lines(), before, "nothing may be appended");

    let under = format!(r#"{{"pad":"{}"}}"#, "x".repeat(8 * 1024 - 11));
    promise_with(&under).expect(0);
    assert_eq!(scratch.lines().len(), 1, "just under the cap is accepted");
}

#[test]
fn meta_and_a_record_on_stdin_may_not_both_be_given() {
    let scratch = Scratch::new();
    let record =
        format!(r#"{{"promise":"ship it","by":"author","to":"publisher","until":"{FUTURE}"}}"#);
    let run = scratch.feed(&["promise", "--meta", META], &record);
    // Silently dropping the flag is the defect this whole feature exists to close, so
    // the ambiguity is refused rather than resolved by guessing.
    run.expect(2);
    assert!(run.stderr.contains("--meta"), "{:?}", run.stderr);
    assert!(scratch.lines().is_empty(), "nothing may be appended");
}

#[test]
fn nested_meta_round_trips_through_every_read_surface_byte_for_byte() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
        "--task",
        "a2a-task-9c1f0e",
        "--meta",
        META,
    ]);
    run.expect(0);
    let id = run.id();

    // 1. the log
    let from_log = serde_json::to_string(&scratch.events()[0]["meta"]).unwrap();

    // 2. show --json
    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let from_show = meta_bytes(&show.json());

    // 3. ls --json
    let ls = scratch.run(&["ls", "--json"]);
    ls.expect(0);
    let rows = ls.json();
    let from_ls = meta_bytes(&rows.as_array().expect("an array")[0]);

    // 4. a2a task — the declaration's meta inside the extension block
    let a2a = scratch.run(&["a2a", "task", "--ext", "v0", &id]);
    a2a.expect(0);
    let block = a2a.json();
    let record = &block["https://github.com/azigler/pinki/ext/promise/v0/promise"];
    let from_a2a = meta_bytes(record);

    for (surface, got) in [
        ("the log", &from_log),
        ("show --json", &from_show),
        ("ls --json", &from_ls),
        ("a2a task", &from_a2a),
    ] {
        assert_eq!(got.as_str(), META, "{surface} did not carry meta verbatim");
    }

    // The A2A block keeps the declaration and its meta under the original key.
    assert_eq!(block.as_object().expect("an object").len(), 1);
    let mut without_provenance = record.clone();
    without_provenance
        .as_object_mut()
        .unwrap()
        .remove("provenance");
    assert_eq!(without_provenance, show.json());
}

#[test]
fn resolve_and_assess_carry_their_own_meta() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship it", "author", "publisher", PAST);

    let resolve_meta = r#"{"by":"expected-gap-watchdog","cites_ref":"sha:9c1f0e"}"#;
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--observer",
            "publisher",
            "--meta",
            r#"{"by":"offboard","window":"w-12"}"#,
        ])
        .expect(0);
    scratch
        .run(&[
            "resolve",
            &id,
            "--satisfied",
            "--evidence",
            "https://example.org/x",
            "--meta",
            resolve_meta,
        ])
        .expect(0);

    let events = scratch.events();
    assert_eq!(events[1]["type"], "assess");
    assert_eq!(events[2]["type"], "resolve");
    assert_eq!(
        serde_json::to_string(&events[2]["meta"]).unwrap(),
        resolve_meta
    );
    // Last on the line there too, after the outcome's own payload.
    assert!(scratch.lines()[2].ends_with(&format!(r#""meta":{resolve_meta}}}"#)));

    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let detail = show.json();
    assert!(
        detail.get("meta").is_none(),
        "the record itself carried none: {detail}"
    );
    assert_eq!(
        serde_json::to_string(&detail["resolution"]["meta"]).unwrap(),
        resolve_meta
    );
    assert_eq!(detail["assessments"][0]["meta"]["by"], "offboard");

    // And the human block shows both, one line each, without pretending to know what
    // any of the keys mean.
    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout
            .contains(&format!("    meta       {resolve_meta}\n")),
        "{:?}",
        text.stdout
    );
    assert!(
        text.stdout
            .contains("      meta     {\"by\":\"offboard\",\"window\":\"w-12\"}\n"),
        "{:?}",
        text.stdout
    );
}

#[test]
fn nested_meta_on_an_amend_round_trips_through_the_line_and_show_byte_for_byte() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);

    scratch
        .run(&["amend", &id, "--until", FUTURE, "--reason", "nudge 1"])
        .expect(0);
    let nudge = scratch.run(&[
        "amend", &id, "--until", FUTURE, "--reason", "nudge 2", "--meta", META,
    ]);
    nudge.expect(0);

    // 1. the log — last on the line, after the reason, and byte for byte.
    let lines = scratch.lines();
    assert!(
        lines[2].ends_with(&format!(r#""meta":{META}}}"#)),
        "{:?}",
        lines[2]
    );
    let events = scratch.events();
    assert_eq!(events[2]["type"], "amend");
    assert_eq!(
        serde_json::to_string(&events[2]["meta"]).unwrap(),
        META,
        "the ledger line did not carry meta verbatim"
    );
    // The rung that said nothing writes no key at all — an absent provenance is not an
    // empty one.
    assert!(
        !events[1].contains_key("meta"),
        "an amend without --meta writes no meta key: {:?}",
        lines[1]
    );

    // 2. show --json, under the horizon the amend spoke.
    let show = scratch.run(&["show", &id, "--json"]);
    show.expect(0);
    let detail = show.json();
    let horizons = detail["horizons"].as_array().expect("horizons");
    assert_eq!(horizons.len(), 3, "{horizons:?}");
    assert!(horizons[0].get("meta").is_none(), "{}", horizons[0]);
    assert!(horizons[1].get("meta").is_none(), "{}", horizons[1]);
    assert_eq!(meta_bytes(&horizons[2]), META, "show --json lost meta");
    assert!(
        detail.get("meta").is_none(),
        "the record itself carried none: {detail}"
    );

    // 3. the human block — one line, under the horizon it belongs to, in the same
    // shape an assessment's provenance is printed in.
    let text = scratch.run(&["show", &id]);
    text.expect(0);
    assert!(
        text.stdout.contains(&format!(
            "  {FUTURE}  watchdog  nudge 2\n      meta     {META}\n"
        )),
        "{:?}",
        text.stdout
    );
}

#[test]
fn an_amends_meta_is_refused_on_the_same_three_rules_as_every_other() {
    let scratch = Scratch::new();
    let id = scratch.promise("hand back the report", "watchdog", "desk", PAST);
    let before = scratch.lines();

    for (meta, expected) in [
        ("[]", "an array"),
        ("{}", "empty object"),
        ("not json at all", "--meta is not JSON"),
    ] {
        let run = scratch.run(&["amend", &id, "--until", FUTURE, "--meta", meta]);
        run.expect(2);
        assert!(run.stderr.contains(expected), "{:?}", run.stderr);
        assert_eq!(scratch.lines(), before, "nothing may be appended");
    }

    // And the shape is checked before the ledger is consulted: an unknown id with a
    // malformed meta is malformed, not a lookup miss.
    let run = scratch.run(&["amend", "pnk_000000", "--until", FUTURE, "--meta", "[]"]);
    run.expect(2);
    assert_eq!(scratch.lines(), before);
}

#[test]
fn show_renders_the_records_meta_on_one_line_when_it_has_one() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "ship it",
        "--by",
        "author",
        "--to",
        "publisher",
        "--until",
        FUTURE,
        "--meta",
        META,
    ]);
    run.expect(0);

    let show = scratch.run(&["show", &run.id()]);
    show.expect(0);
    assert!(
        show.stdout.contains(&format!("  meta         {META}\n")),
        "one line, as JSON, under the record's own fields: {:?}",
        show.stdout
    );
}

#[test]
fn the_fold_ignores_meta_on_every_event() {
    let scratch = Scratch::new();
    // A ledger with something in every state the fold computes: an antecedent that is
    // satisfied, a dependent that detaches, one overdue, one assessed, one cancelled.
    let a = scratch.promise("send the draft schema", "author", "reviewer", FUTURE);
    let b = scratch
        .run(&[
            "promise",
            "hand back a review",
            "--by",
            "reviewer",
            "--to",
            "author",
            "--until",
            FUTURE,
            "--on",
            &a,
        ])
        .id();
    let late = scratch.promise("ship it", "author", "publisher", PAST);
    let doomed = scratch.promise("index it", "publisher", "author", FUTURE);
    // One moved horizon, so `amend` is in the ledger this property is claimed over —
    // onto a rung that is also in the past, which keeps the state it computes stable
    // and the claim about `meta` the only thing under test.
    scratch
        .run(&[
            "amend",
            &late,
            "--until",
            PAST_PLUS_15,
            "--reason",
            "nudge 1",
        ])
        .expect(0);
    scratch
        .run(&[
            "resolve",
            &a,
            "--satisfied",
            "--evidence",
            "https://example.org/x",
        ])
        .expect(0);
    scratch
        .run(&["resolve", &doomed, "--cancelled", "--reason", "withdrawn"])
        .expect(0);
    scratch
        .run(&["assess", &late, "--violated", "--observer", "publisher"])
        .expect(0);

    let states = |scratch: &Scratch| -> Vec<(String, String)> {
        let run = scratch.run(&["ls", "--all", "--json"]);
        run.expect(0);
        run.json()
            .as_array()
            .expect("an array")
            .iter()
            .map(|row| {
                (
                    row["id"].as_str().expect("an id").to_string(),
                    row["state"].as_str().expect("a state").to_string(),
                )
            })
            .collect()
    };
    let detail_of = |scratch: &Scratch, id: &str| -> serde_json::Value {
        let run = scratch.run(&["show", id, "--json"]);
        run.expect(0);
        run.json()
    };

    let before = states(&scratch);
    // The baseline is only worth as much as the states it actually covers.
    assert_eq!(
        before,
        vec![
            (a, "satisfied".to_string()),
            (b, "detached".to_string()),
            (late.clone(), "overdue".to_string()),
            (doomed, "cancelled".to_string()),
        ]
    );
    let details_before: Vec<serde_json::Value> = before
        .iter()
        .map(|(id, _)| detail_of(&scratch, id))
        .collect();
    // Every event type is in the file, including the one this ledger exists to add.
    let types: Vec<String> = scratch
        .events()
        .iter()
        .map(|event| event["type"].as_str().expect("a type").to_string())
        .collect();
    for kind in ["promise", "amend", "resolve", "assess"] {
        assert!(types.iter().any(|t| t == kind), "no {kind} in {types:?}");
    }

    // Now put a different meta on every single event — including keys that look like
    // fields the fold does read.
    scratch.rewrite(|n, event| {
        let meta = serde_json::json!({
            "n": n,
            "until": "1999-01-01T00:00:00Z",
            "on": "pnk_000000",
            "state": "satisfied",
            "as": "released",
            "nested": {"deep": [n, {"deeper": true}]},
        });
        event.insert("meta".to_string(), meta);
    });

    let after = states(&scratch);
    assert_eq!(
        before, after,
        "no meta anywhere in a ledger may change a computed state"
    );

    // The same for the per-promise read: state, resolution, horizons and assessments
    // are untouched, and the meta rides along beside them. Strip the provenance back
    // off and every byte of the read surface is what it was before any of it existed.
    for ((id, _), was) in before.iter().zip(&details_before) {
        let detail = detail_of(&scratch, id);
        assert!(detail["meta"].is_object(), "{id}: {detail}");
        assert_eq!(detail["meta"]["state"], "satisfied");
        assert_eq!(
            detail["state"],
            before
                .iter()
                .find(|(other, _)| other == id)
                .map(|(_, state)| state.as_str())
                .expect("a state")
        );
        assert_eq!(
            serde_json::to_string(&without_meta(&detail)).unwrap(),
            serde_json::to_string(was).unwrap(),
            "{id}: meta changed a read surface it may only ride on"
        );
    }

    // The amended one, specifically: the horizon still reads off the event's own
    // `until`, not off the `until` key sitting inside its `meta` — the whole reason
    // that key is in the rewrite.
    let amended = detail_of(&scratch, &late);
    assert_eq!(amended["until"], PAST_PLUS_15);
    let horizons = amended["horizons"].as_array().expect("horizons");
    assert_eq!(horizons.len(), 2, "{horizons:?}");
    assert_eq!(horizons[1]["until"], PAST_PLUS_15);
    assert_eq!(horizons[1]["reason"], "nudge 1");
    assert_eq!(horizons[1]["meta"]["until"], "1999-01-01T00:00:00Z");
    // The declaration's horizon carries no meta of its own, whatever the `promise`
    // line holds: the record's provenance is handed back with the record.
    assert!(
        horizons[0].get("meta").is_none(),
        "the declared horizon speaks no provenance: {}",
        horizons[0]
    );
}

// ------------------------------------------------------------------ export

const EXPORT_NOW: &str = "2026-09-01T12:00:00Z";

#[test]
fn export_empty_ledger_is_a_versioned_document_and_leaves_the_file_alone() {
    let scratch = Scratch::new();
    scratch.touch();
    let run = scratch.run(&["export", "--now", EXPORT_NOW]);
    run.expect(0);
    let document = run.json();
    assert_eq!(document.as_object().unwrap().len(), 4);
    assert_eq!(document["format"], "pinki-export");
    assert_eq!(document["version"], 1);
    assert_eq!(document["summary"]["total"], 0);
    assert_eq!(document["promises"], serde_json::json!([]));
    let states = document["summary"]["states"].as_object().unwrap();
    assert_eq!(states.len(), 7);
    assert!(states.values().all(|count| count == 0));
    assert_eq!(
        run.stdout,
        scratch.run(&["export", "--now", EXPORT_NOW]).stdout
    );
    assert_eq!(scratch.run(&["export", "--format", "jsonl"]).stdout, "");
    assert_eq!(
        fs::read_to_string(scratch.ledger()).expect("the ledger is still there"),
        "",
        "export must not write to the ledger"
    );
}

#[test]
fn export_carries_the_full_history_and_provenance_in_both_formats() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise",
            "send the draft",
            "--id",
            "root",
            "--by",
            "author",
            "--to",
            "reviewer",
            "--until",
            FUTURE,
        ])
        .expect(0);
    scratch
        .run(&[
            "promise",
            "hand back a review",
            "--id",
            "review",
            "--by",
            "reviewer",
            "--to",
            "author",
            "--on",
            "root",
            "--until",
            "2026-09-02T00:00:00Z",
            "--task",
            "a2a-91",
            "--meta",
            r#"{"source":"fleet"}"#,
        ])
        .expect(0);
    scratch
        .run(&[
            "amend",
            "review",
            "--until",
            "2026-09-03T00:00:00Z",
            "--reason",
            "draft late",
            "--meta",
            r#"{"attempt":1}"#,
        ])
        .expect(0);
    scratch
        .run(&[
            "amend",
            "review",
            "--until",
            "2026-09-04T00:00:00Z",
            "--reason",
            "new window",
        ])
        .expect(0);
    scratch
        .run(&[
            "assess",
            "review",
            "--violated",
            "--observer",
            "author",
            "--note",
            "late",
            "--meta",
            r#"{"source":"observer"}"#,
        ])
        .expect(0);
    scratch
        .run(&["assess", "review", "--violated", "--observer", "publisher"])
        .expect(0);
    scratch
        .run(&[
            "resolve",
            "review",
            "--satisfied",
            "--evidence",
            "sha:abc",
            "--meta",
            r#"{"source":"resolver"}"#,
        ])
        .expect(0);
    scratch.rewrite(|n, event| {
        event.insert(
            "ts".into(),
            serde_json::json!(
                [
                    "2026-08-28T00:00:00Z",
                    "2026-08-29T00:00:00Z",
                    "2026-09-03T00:00:00Z",
                    "2026-09-02T00:00:00Z",
                    "2026-09-05T00:00:00Z",
                    "2026-09-04T00:00:00Z",
                    "2026-09-06T00:00:00Z",
                ][n]
            ),
        );
    });
    let before = scratch.lines();
    let args = ["export", "--now", EXPORT_NOW];
    let first = scratch.run(&args);
    first.expect(0);
    assert_eq!(
        first.stdout,
        scratch.run(&args).stdout,
        "fixed now fixes bytes"
    );
    let document = first.json();
    assert_eq!(document["summary"]["total"], 2);
    assert_eq!(document["summary"]["states"]["satisfied"], 1);
    assert_eq!(document["summary"]["states"]["detached"], 1);
    let rows = document["promises"].as_array().unwrap();
    assert_eq!(rows[0]["id"], "root");
    let review = &rows[1];
    assert_eq!(review["id"], "review");
    assert_eq!(review["promise"], "hand back a review");
    assert_eq!(review["by"], "reviewer");
    assert_eq!(review["to"], "author");
    assert_eq!(review["on"], "root");
    assert_eq!(review["task"], "a2a-91");
    assert_eq!(review["meta"]["source"], "fleet");
    assert_eq!(
        review["until"], "2026-09-04T00:00:00Z",
        "last log amend wins"
    );
    assert_eq!(review["original_until"], "2026-09-02T00:00:00Z");
    assert_eq!(review["created_at"], "2026-08-29T00:00:00Z");
    assert_eq!(review["state"], "satisfied");
    let amendments = review["amendments"].as_array().unwrap();
    assert_eq!(amendments.len(), 2);
    assert_eq!(amendments[0]["at"], "2026-09-02T00:00:00Z");
    assert_eq!(amendments[0]["until"], "2026-09-04T00:00:00Z");
    assert_eq!(amendments[0]["reason"], "new window");
    assert_eq!(amendments[1]["at"], "2026-09-03T00:00:00Z");
    assert_eq!(amendments[1]["meta"]["attempt"], 1);
    assert_eq!(review["resolution"]["as"], "satisfied");
    assert_eq!(review["resolution"]["by"], "reviewer");
    assert_eq!(
        review["resolution"]["evidence"],
        serde_json::json!(["sha:abc"])
    );
    assert_eq!(review["resolution"]["at"], "2026-09-06T00:00:00Z");
    assert_eq!(review["resolution"]["meta"]["source"], "resolver");
    let assessments = review["assessments"].as_array().unwrap();
    assert_eq!(assessments.len(), 2);
    assert_eq!(assessments[0]["observer"], "publisher");
    assert_eq!(assessments[1]["observer"], "author");
    assert_eq!(assessments[1]["state"], "violated");
    assert_eq!(assessments[1]["note"], "late");
    assert_eq!(assessments[1]["meta"]["source"], "observer");

    let jsonl = scratch.run(&["export", "--format", "jsonl", "--now", EXPORT_NOW]);
    jsonl.expect(0);
    let lines: Vec<serde_json::Value> = jsonl
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        lines, *rows,
        "JSONL has the same promise objects, no summary line"
    );
    assert_eq!(scratch.lines(), before, "export never appends");
}

#[test]
fn export_carries_supersede_and_post_resolution_assessments_in_both_formats() {
    let scratch = Scratch::new();
    let id = scratch.promise("ship the schema", "debtor", "creditor", FUTURE);
    scratch
        .run(&["assess", &id, "--violated", "--observer", "watchdog"])
        .expect(0);
    scratch.rewrite(|n, event| {
        if n == 1 {
            event.insert("ts".into(), "2026-01-01T00:00:00Z".into());
        }
    });
    let prior = assessment_ts(&scratch, &id, 0);
    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", "sha:9c1f0e"])
        .expect(0);
    scratch
        .run(&[
            "assess",
            &id,
            "--retracted",
            "--observer",
            "watchdog",
            "--supersedes",
            &prior,
        ])
        .expect(0);
    let later = assessment_ts(&scratch, &id, 1);
    let ledger = scratch.lines();

    let json = scratch.run(&["export", "--now", EXPORT_NOW]);
    json.expect(0);
    let document = json.json();
    assert_eq!(document["version"], 1);
    let assessments = &document["promises"][0]["assessments"];
    assert_eq!(assessments.as_array().unwrap().len(), 2);
    assert_eq!(assessments[0]["state"], "violated");
    assert_eq!(assessments[0]["superseded_by"], later);
    assert!(assessments[0].get("supersedes").is_none());
    assert!(assessments[0].get("after_resolution").is_none());
    assert_eq!(assessments[1]["state"], "retracted");
    assert_eq!(assessments[1]["supersedes"], prior);
    assert!(assessments[1].get("superseded_by").is_none());
    assert_eq!(assessments[1]["after_resolution"], true);

    let jsonl = scratch.run(&["export", "--format", "jsonl", "--now", EXPORT_NOW]);
    jsonl.expect(0);
    let rows: Vec<serde_json::Value> = jsonl
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows, *document["promises"].as_array().unwrap());
    assert_eq!(scratch.lines(), ledger, "export never appends");
}

#[test]
fn export_of_an_old_ledger_keeps_its_exact_v1_bytes() {
    let scratch = Scratch::new();
    scratch.touch();
    fs::write(
        scratch.ledger(),
        concat!(
            "{\"ts\":\"2026-01-01T00:00:00Z\",\"type\":\"promise\",\"id\":\"old\",\"promise\":\"ship\",\"by\":\"a\",\"to\":\"b\",\"until\":\"2099-01-01T00:00:00Z\"}\n",
            "{\"ts\":\"2026-01-02T00:00:00Z\",\"type\":\"assess\",\"promise\":\"old\",\"state\":\"violated\",\"observer\":\"watchdog\"}\n",
        ),
    )
    .unwrap();
    let before = scratch.lines();

    let json = scratch.run(&["export", "--now", EXPORT_NOW]);
    json.expect(0);
    assert_eq!(
        json.stdout,
        concat!(
            "{\"format\":\"pinki-export\",\"version\":1,\"summary\":{\"total\":1,\"states\":{\"cancelled\":0,\"conditional\":0,\"detached\":1,\"expired\":0,\"overdue\":0,\"released\":0,\"satisfied\":0}},",
            "\"promises\":[{\"id\":\"old\",\"promise\":\"ship\",\"by\":\"a\",\"to\":\"b\",\"until\":\"2099-01-01T00:00:00Z\",\"original_until\":\"2099-01-01T00:00:00Z\",\"amendments\":[],\"state\":\"detached\",\"resolution\":null,\"assessments\":[{\"state\":\"violated\",\"observer\":\"watchdog\",\"at\":\"2026-01-02T00:00:00Z\"}],\"created_at\":\"2026-01-01T00:00:00Z\"}]}\n",
        )
    );
    assert_eq!(scratch.lines(), before);
}

#[test]
fn export_filters_combine_and_since_is_inclusive() {
    let scratch = Scratch::new();
    for (id, by, to, until) in [
        ("a", "alice", "bob", PAST),
        ("b", "alice", "carol", FUTURE),
        ("c", "dana", "bob", FUTURE),
    ] {
        scratch
            .run(&[
                "promise", id, "--id", id, "--by", by, "--to", to, "--until", until,
            ])
            .expect(0);
    }
    scratch
        .run(&["resolve", "c", "--cancelled", "--reason", "withdrawn"])
        .expect(0);
    scratch.rewrite(|n, event| {
        event.insert(
            "ts".into(),
            serde_json::json!(
                [
                    "2026-08-28T00:00:00Z",
                    "2026-08-29T00:00:00Z",
                    "2026-08-30T00:00:00Z",
                    "2026-08-31T00:00:00Z",
                ][n]
            ),
        );
    });
    let ids = |args: &[&str]| -> Vec<String> {
        scratch.run(args).expect(0).json()["promises"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        ids(&["export", "--now", EXPORT_NOW, "--state", "overdue"]),
        ["a"]
    );
    assert_eq!(
        ids(&["export", "--now", EXPORT_NOW, "--debtor", "alice"]),
        ["a", "b"]
    );
    assert_eq!(
        ids(&["export", "--now", EXPORT_NOW, "--creditor", "bob"]),
        ["a", "c"]
    );
    assert_eq!(
        ids(&[
            "export",
            "--now",
            EXPORT_NOW,
            "--since",
            "2026-08-29T00:00:00Z"
        ]),
        ["b", "c"]
    );
    assert_eq!(
        ids(&[
            "export",
            "--now",
            EXPORT_NOW,
            "--state",
            "detached",
            "--state",
            "overdue",
            "--debtor",
            "alice",
            "--creditor",
            "carol",
            "--since",
            "2026-08-29T00:00:00Z"
        ]),
        ["b"]
    );
    let shifted = scratch.run(&["export", "--now", "2019-01-01T00:00:00Z"]);
    shifted.expect(0);
    assert_eq!(shifted.json()["summary"]["states"]["overdue"], 0);
    assert_eq!(scratch.run(&["export", "--now", "not-a-date"]).code, 2);
    assert_eq!(scratch.run(&["export", "--since", "not-a-date"]).code, 2);
}

#[test]
fn export_sorts_declarations_by_time_then_id_not_ledger_order() {
    let scratch = Scratch::new();
    for id in ["c", "b", "a"] {
        scratch
            .run(&[
                "promise", id, "--id", id, "--by", "debtor", "--to", "creditor", "--until", FUTURE,
            ])
            .expect(0);
    }
    scratch.rewrite(|n, event| {
        event.insert(
            "ts".into(),
            serde_json::json!(
                [
                    "2026-08-30T00:00:00Z",
                    "2026-08-30T00:00:00Z",
                    "2026-08-29T00:00:00Z",
                ][n]
            ),
        );
    });
    let rows = scratch.run(&["export", "--now", EXPORT_NOW]).json()["promises"]
        .as_array()
        .unwrap()
        .clone();
    let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
}

#[test]
fn export_refuses_a_malformed_ledger_line_like_ls() {
    let scratch = Scratch::new();
    scratch.promise("send it", "alice", "bob", FUTURE);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(scratch.ledger())
        .unwrap();
    writeln!(file, "{{not json").unwrap();
    let before = scratch.lines();
    let exported = scratch.run(&["export", "--now", EXPORT_NOW]);
    let listed = scratch.run(&["ls", "--all", "--json"]);
    exported.expect(1);
    listed.expect(1);
    assert!(exported.stdout.is_empty());
    assert_eq!(exported.stderr, listed.stderr);
    assert!(exported.stderr.contains("line 2"));
    assert_eq!(scratch.lines(), before);
}

// ------------------------------------------------------------ what stays uncovered
//
#[test]
fn backdated_stdin_declaration_and_resolve_fold_with_supplied_sources() {
    let scratch = Scratch::new();
    let input = format!(
        r#"{{"id":"import-1","promise":"ship history","by":"debtor","to":"creditor","until":"{PAST}","ts":"2020-01-01T00:00:00Z"}}"#
    );
    scratch.feed(&["promise"], &input).expect(0);
    scratch
        .run(&[
            "resolve",
            "import-1",
            "--satisfied",
            "--evidence",
            "sha:abc",
            "--ts",
            "2020-01-02T00:00:00Z",
        ])
        .expect(0);
    let detail = scratch.run(&["show", "import-1", "--json"]).json();
    assert_eq!(detail["state"], "satisfied");
    assert_eq!(detail["ts"], "2020-01-01T00:00:00Z");
    assert_eq!(detail["source"], "supplied");
    assert_eq!(detail["horizons"][0]["source"], "supplied");
    assert_eq!(detail["resolution"]["source"], "supplied");
    let listed = scratch.run(&["ls", "--all", "--json"]).json();
    assert_eq!(listed[0]["ts"], "2020-01-01T00:00:00Z");
    assert_eq!(listed[0]["source"], "supplied");
    assert!(scratch
        .run(&["show", "import-1"])
        .stdout
        .contains("(supplied)"));
    assert!(scratch
        .events()
        .iter()
        .all(|event| event["source"] == "supplied"));
}

#[test]
fn ts_flag_also_works_with_a_stdin_record_but_refuses_two_timestamps() {
    let scratch = Scratch::new();
    let record = format!(
        r#"{{"id":"import-flag","promise":"old work","by":"debtor","to":"creditor","until":"{FUTURE}"}}"#
    );
    scratch.feed(&["promise", "--ts", PAST], &record).expect(0);
    assert_eq!(scratch.events()[0]["source"], "supplied");
    let duplicate = format!(
        r#"{{"promise":"again","by":"debtor","to":"creditor","until":"{FUTURE}","ts":"{PAST}"}}"#
    );
    let run = scratch.feed(&["promise", "--ts", PAST], &duplicate);
    run.expect(2);
    assert!(run.stderr.contains("both supply the event timestamp"));
    assert_eq!(scratch.lines().len(), 1);
}

#[test]
fn cli_stamped_resolve_reads_cli_and_old_rows_keep_source_absent() {
    let scratch = Scratch::new();
    let id = scratch.promise("old promise", "debtor", "creditor", FUTURE);
    scratch.rewrite(|_, event| {
        event.remove("source");
    });
    let before = scratch.run(&["show", &id, "--json"]).json();
    assert!(before.get("source").is_none());
    assert!(before["horizons"][0].get("source").is_none());
    scratch
        .run(&["resolve", &id, "--satisfied", "--evidence", "sha:abc"])
        .expect(0);
    let detail = scratch.run(&["show", &id, "--json"]).json();
    assert!(detail.get("source").is_none());
    assert_eq!(detail["resolution"]["source"], "cli");
    assert!(!scratch.run(&["show", &id]).stdout.contains("(supplied)"));
}

#[test]
fn supplied_future_timestamp_is_refused_without_an_append() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise",
        "future history",
        "--by",
        "debtor",
        "--to",
        "creditor",
        "--until",
        FUTURE,
        "--ts",
        FUTURE,
    ]);
    run.expect(2);
    assert!(
        run.stderr.contains("300 seconds of clock skew (§4"),
        "{}",
        run.stderr
    );
    assert!(scratch.lines().is_empty());
}

#[test]
fn supplied_assessment_cannot_duplicate_an_observers_second() {
    let scratch = Scratch::new();
    let id = scratch.promise("judge this", "debtor", "creditor", FUTURE);
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--observer",
            "watchdog",
            "--ts",
            "2020-01-01T00:00:00Z",
        ])
        .expect(0);
    let duplicate = scratch.run(&[
        "assess",
        &id,
        "--violated",
        "--observer",
        "watchdog",
        "--ts",
        "2019-12-31T16:00:00-08:00",
    ]);
    duplicate.expect(1);
    assert!(
        duplicate.stderr.contains("already assessed"),
        "{}",
        duplicate.stderr
    );
    assert_eq!(scratch.lines().len(), 2);
    let detail = scratch.run(&["show", &id, "--json"]).json();
    assert_eq!(detail["assessments"][0]["source"], "supplied");
}

#[test]
fn supplied_amend_and_assess_sources_reach_show() {
    let scratch = Scratch::new();
    let id = scratch.promise("move and judge", "debtor", "creditor", FUTURE);
    scratch
        .run(&["amend", &id, "--until", FUTURE, "--ts", PAST])
        .expect(0);
    scratch
        .run(&[
            "assess",
            &id,
            "--violated",
            "--observer",
            "creditor",
            "--ts",
            "2020-01-02T00:00:00Z",
        ])
        .expect(0);
    let detail = scratch.run(&["show", &id, "--json"]).json();
    assert_eq!(detail["horizons"][1]["source"], "supplied");
    assert_eq!(detail["assessments"][0]["source"], "supplied");
    let text = scratch.run(&["show", &id]);
    text.expect(0);
    // Two arms print this marker, one on the amended horizon and one on the assessment.
    // `contains` would stay green with either arm deleted, so pin both full lines.
    assert_eq!(
        text.stdout.matches("(supplied)").count(),
        2,
        "{}",
        text.stdout
    );
    assert!(text.stdout.lines().any(|line| {
        line.starts_with("    ") && line.contains(FUTURE) && line.ends_with("  (supplied)")
    }));
    assert!(text.stdout.lines().any(|line| {
        line.contains("2020-01-02T00:00:00Z")
            && line.contains("violated")
            && line.ends_with("  (supplied)")
    }));
}

#[test]
fn record_ref_handles_a_cycle_and_corrections_to_cancelled_and_refused() {
    let scratch = Scratch::new();
    for (id, on) in [("cycle-a", "cycle-b"), ("cycle-b", "cycle-a")] {
        scratch
            .run(&[
                "promise", id, "--id", id, "--by", "debtor", "--to", "creditor", "--until", FUTURE,
                "--on", on,
            ])
            .expect(0);
    }
    let args = ["a2a", "task", "--node", "box", "--seat", "aaif", "cycle-a"];
    let before = scratch.run(&args).json()[V1_KEY][0]["provenance"]["record_ref"].clone();
    assert!(
        before.as_str().is_some_and(|r| r
            .strip_prefix("box:sha256:")
            .is_some_and(|hex| hex.len() == 64
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))),
        "{before}"
    );
    scratch
        .run(&[
            "resolve",
            "cycle-a",
            "--cancelled",
            "--reason",
            "wrong",
            "--by",
            "debtor",
        ])
        .expect(0);
    scratch
        .run(&[
            "correct",
            "cycle-a",
            "--as",
            "refused",
            "--reason",
            "will not do it",
            "--by",
            "debtor",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, "cycle-a"), "refused");
    let corrected_text = scratch.run(&["show", "cycle-a"]);
    corrected_text.expect(0);
    assert!(corrected_text.stdout.contains("source   cli"));
    let after = scratch.run(&args).json()[V1_KEY][0]["provenance"]["record_ref"].clone();
    assert_ne!(before, after);
    scratch
        .run(&[
            "correct",
            "cycle-a",
            "--as",
            "cancelled",
            "--reason",
            "still wrong",
            "--by",
            "debtor",
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, "cycle-a"), "cancelled");
}

#[test]
fn malformed_ledger_instants_fail_the_specific_read_gate() {
    let scratch = Scratch::new();
    let id = scratch.promise("time check", "debtor", "creditor", PAST);
    scratch.rewrite(|_, event| {
        event.insert("until".into(), serde_json::json!("not-an-instant"));
    });
    let lapsed = scratch.run(&["resolve", &id, "--lapsed", "--by", "observer"]);
    lapsed.expect(1);
    assert!(lapsed.stderr.contains("cannot be evaluated as an instant"));
    scratch.rewrite(|_, event| {
        event.insert("ts".into(), serde_json::json!("not-an-instant"));
    });
    let exported = scratch.run(&["export", "--since", PAST]);
    exported.expect(1);
    assert!(exported.stderr.contains("unreadable declaration timestamp"));
    assert!(exported.stdout.is_empty());
}

#[test]
fn error_inputs_are_rejected_before_a_ledger_append() {
    let scratch = Scratch::new();
    let id = scratch.promise("error checks", "debtor", "creditor", PAST);
    let before = scratch.lines();
    for outcome in ["--lapsed", "--refused"] {
        let evidence = scratch.run(&[
            "resolve",
            &id,
            outcome,
            "--by",
            "debtor",
            "--evidence",
            "sha:x",
        ]);
        evidence.expect(2);
        assert!(evidence.stderr.contains("--evidence is not accepted"));
        let missing_by = scratch.run(&["resolve", &id, outcome]);
        missing_by.expect(2);
        assert!(missing_by.stderr.contains("requires --by WHO"));
    }
    let bad_ts = scratch.run(&[
        "assess",
        &id,
        "--violated",
        "--observer",
        "watcher",
        "--ts",
        "bad",
    ]);
    bad_ts.expect(2);
    assert!(bad_ts.stderr.contains("not an ISO-8601 instant"));
    assert_eq!(scratch.lines(), before);

    scratch
        .run(&[
            "resolve",
            &id,
            "--cancelled",
            "--reason",
            "wrong",
            "--by",
            "debtor",
        ])
        .expect(0);
    let corrected_before = scratch.lines();
    let blank_evidence = scratch.run(&[
        "correct",
        &id,
        "--as",
        "satisfied",
        "--reason",
        "fixed",
        "--by",
        "debtor",
        "--evidence",
        " ",
    ]);
    blank_evidence.expect(2);
    assert!(blank_evidence
        .stderr
        .contains("an --evidence value is empty"));
    let disallowed = scratch.run(&[
        "correct",
        &id,
        "--as",
        "released",
        "--reason",
        "fixed",
        "--by",
        "debtor",
        "--evidence",
        "sha:x",
    ]);
    disallowed.expect(2);
    assert!(disallowed.stderr.contains("--evidence is not accepted"));
    assert_eq!(scratch.lines(), corrected_before);
}

#[test]
fn export_released_and_empty_tree_and_v0_multi_id() {
    let scratch = Scratch::new();
    scratch.touch();
    let empty_tree = scratch.run(&["ls", "--tree"]);
    empty_tree.expect(0);
    assert!(empty_tree.stderr.contains("holds no promises"));
    let a = scratch.promise("first", "debtor", "creditor", FUTURE);
    let b = scratch.promise("second", "debtor", "creditor", FUTURE);
    let multi = scratch.run(&["a2a", "task", "--ext", "v0", &a, &b]);
    multi.expect(2);
    assert!(multi.stderr.contains("exactly one ID"));
    scratch.run(&["resolve", &a, "--released"]).expect(0);
    let export = scratch.run(&["export"]);
    export.expect(0);
    let rows = export.json()["promises"].as_array().unwrap().clone();
    let released = rows.iter().find(|row| row["id"] == a).unwrap();
    assert_eq!(released["resolution"]["as"], "released");
}

#[cfg(unix)]
#[test]
fn a2a_reports_non_utf8_node_and_failed_hostname() {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let id = scratch.promise("address", "debtor", "creditor", FUTURE);
    let args = ["a2a", "task", "--seat", "aaif", &id];
    let bad_env = Command::new(BIN)
        .args(args)
        .current_dir(&scratch.dir)
        .env("PINKI_LEDGER", scratch.ledger())
        .env("PINKI_NODE", OsString::from_vec(vec![0xff]))
        .output()
        .expect("run with a non-UTF-8 node");
    assert_eq!(bad_env.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_env.stderr).contains("PINKI_NODE is not valid text"));

    let fake_bin = scratch.dir.join("bin");
    fs::create_dir(&fake_bin).unwrap();
    let hostname = fake_bin.join("hostname");
    fs::write(&hostname, "#!/bin/sh\nexit 17\n").unwrap();
    let mut perms = fs::metadata(&hostname).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&hostname, perms).unwrap();
    let failed_host = Command::new(BIN)
        .args(args)
        .current_dir(&scratch.dir)
        .env("PINKI_LEDGER", scratch.ledger())
        .env_remove("PINKI_NODE")
        .env("PATH", &fake_bin)
        .output()
        .expect("run with a failing hostname command");
    assert_eq!(failed_host.status.code(), Some(1));
    // The `hostname -s` failure arm, not the spawn-failure arm: its wording ends in the command.
    assert!(
        String::from_utf8_lossy(&failed_host.stderr)
            .contains("cannot read short hostname with `hostname -s`"),
        "{}",
        String::from_utf8_lossy(&failed_host.stderr)
    );
}

#[cfg(unix)]
#[test]
fn a_missing_hostname_command_fails_with_the_spawn_error() {
    let scratch = Scratch::new();
    let id = scratch.promise("address", "debtor", "creditor", FUTURE);
    // An empty PATH, and a scratch directory with no `hostname` in it, so spawning fails.
    let spawn_failed = Command::new(BIN)
        .args(["a2a", "task", "--seat", "aaif", &id])
        .current_dir(&scratch.dir)
        .env("PINKI_LEDGER", scratch.ledger())
        .env_remove("PINKI_NODE")
        .env("PATH", "")
        .output()
        .expect("run with no hostname command");
    assert_eq!(spawn_failed.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&spawn_failed.stderr);
    assert!(
        stderr.contains("cannot read short hostname: No such file or directory (os error 2)"),
        "{stderr}"
    );
    assert!(!stderr.contains("hostname -s"), "{stderr}");
}

// `cargo llvm-cov report --show-missing-lines` names nineteen source lines that
// no test executes. Each is listed here with the reason, because an unexplained gap and
// a deliberate one look identical in a coverage report — and the deliberate ones should
// stay deliberate rather than be closed by a test that asserts nothing.
//
// Unreachable defensive code — the arm exists so the fold cannot panic on a ledger
// somebody else wrote, and the surrounding code makes it unconstructible:
//
//   src/state.rs 333  graph walk finds no view. Its roots and child ids come from
//                     the fold, which creates the corresponding views.
//   src/state.rs 555   `_ => State::Conditional` when a declared id has no memo entry.
//                      Every id in `order` is solved before this runs, and `solve`
//                      only ever terminates with `Memo::Done`.
//   src/state.rs 697-699  the dangling arm in `solve`, for an id with no record.
//                      `solve` is called only for ids in `records`, and an antecedent
//                      is `contains_key`-checked before it is pushed on the stack, so
//                      `self.records.get(current)` is always `Some`.
//   src/state.rs 718   `None => State::Detached` for a resolution that is not one.
//                      Only `EventBody::Resolve` events enter `resolutions`, and
//                      `Event::resolution()` returns `Some` for exactly those.
//   src/verbs.rs 911   `_ => None` over `view.assessments`, which `fold` fills only
//                      from `EventBody::Assess` events.
//   src/verbs.rs 737  correction `--as` fallback: clap accepts only the five outcomes.
//   src/verbs.rs 1384,1475,1501,1557  typed event fallbacks: the fold stores only
//                      matching event types in these read-model fields.
//   src/export.rs 300,324  typed event fallbacks: the fold stores only Assess and
//                      Correct events in the corresponding collections.
//
// Unreachable from a test harness:
//
//   src/verbs.rs 333   the `io::stdin().is_terminal()` refusal. A child spawned by a
//                      test never has a tty on stdin, and giving it one would mean a
//                      pty dependency — which Cargo.toml exists to refuse. Exercised
//                      by hand: `pinki promise` at a prompt.
//
// Test-internal — the failure arm of an assertion, which by construction does not run
// while the suite is green:
//
//   src/event.rs 728      `panic!` in `every_event_type_round_trips`.
//   src/event.rs 928      `panic!` in `meta_survives_a_round_trip_on_every_event_type`.
//   src/ledger.rs 721,734 `other => panic!("expected Malformed, …")`.
//
// One more thing a reader should not have to rediscover: the summary's "Missed Lines"
// column is larger than this list (55 against 19). The difference is not a set of
// hidden gaps — no source line accounts for it. pinki is built twice under coverage,
// once as the binary the tests here drive and once as the unit-test harness, and a
// function present in both but exercised in only one is billed as missed lines against
// the copy that never ran it. `--show-missing-lines` and the annotated `--text` report
// both merge the two and agree on the nineteen lines above.

#[test]
fn on_time_uses_current_horizon_and_winning_resolution() {
    let scratch = Scratch::new();
    let until = "2020-01-02T00:00:00Z";
    let later = "2020-01-03T00:00:00Z";
    for (id, at, amended, corrected, expected) in [
        ("boundary", until, false, false, true),
        ("early", PAST, false, false, true),
        ("late", later, false, false, false),
        ("replanned", later, true, false, true),
        ("corrected", later, false, true, true),
        ("corrected-early", PAST, false, true, true),
    ] {
        scratch
            .run(&[
                "promise", "ship", "--id", id, "--by", "a", "--to", "b", "--until", until, "--ts",
                PAST,
            ])
            .expect(0);
        if amended {
            scratch
                .run(&["amend", id, "--until", later, "--ts", PAST])
                .expect(0);
        }
        if corrected {
            scratch
                .run(&[
                    "resolve",
                    id,
                    "--cancelled",
                    "--reason",
                    "wrong",
                    "--ts",
                    until,
                ])
                .expect(0);
            scratch
                .run(&[
                    "correct",
                    id,
                    "--as",
                    "satisfied",
                    "--by",
                    "a",
                    "--reason",
                    "fixed",
                    "--evidence",
                    "sha:done",
                    "--ts",
                    at,
                ])
                .expect(0);
        } else {
            scratch
                .run(&[
                    "resolve",
                    id,
                    "--satisfied",
                    "--evidence",
                    "sha:done",
                    "--ts",
                    at,
                ])
                .expect(0);
        }
        let shown = scratch.run(&["show", id, "--json"]);
        shown.expect(0);
        assert_eq!(shown.json()["on_time"], expected, "{id}");
        let marker = if expected {
            "satisfied (on time)"
        } else {
            "satisfied (late)"
        };
        for args in [
            vec!["show", id],
            vec!["ls", "--all"],
            vec!["ls", "--tree", "--all"],
        ] {
            let human = scratch.run(&args);
            human.expect(0);
            assert!(
                human
                    .stdout
                    .lines()
                    .any(|line| line.contains(id) && line.contains(marker)),
                "{}",
                human.stdout
            );
        }
        let a2a = scratch.run(&["a2a", "task", "--ext", "v0", id]);
        a2a.expect(0);
        assert!(a2a
            .json()
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .get("on_time")
            .is_none());
    }
    let exported = scratch.run(&["export"]);
    exported.expect(0);
    let document = exported.json();
    assert_eq!(document["summary"]["states"]["satisfied"], 6);
    assert_eq!(document["summary"]["satisfied_on_time"], 5);
    assert_eq!(document["summary"]["satisfied_late"], 1);
    let jsonl = scratch.run(&["export", "--format", "jsonl"]);
    jsonl.expect(0);
    let lines: Vec<serde_json::Value> = jsonl
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(serde_json::json!(lines), document["promises"]);
    for promise in document["promises"].as_array().unwrap() {
        let id = promise["id"].as_str().unwrap();
        assert_eq!(
            promise["on_time"],
            scratch.run(&["show", id, "--json"]).json()["on_time"]
        );
        assert_eq!(promise["original_until"], until);
    }
    let filtered = scratch.run(&["export", "--state", "detached"]);
    filtered.expect(0);
    assert_eq!(document["summary"]["satisfied_unknown"], 0);
    for key in ["satisfied_on_time", "satisfied_late", "satisfied_unknown"] {
        assert!(filtered.json()["summary"].get(key).is_none());
    }
}

#[test]
fn on_time_is_absent_for_every_non_satisfied_state() {
    let scratch = Scratch::new();
    for state in [
        "detached",
        "overdue",
        "conditional",
        "expired",
        "released",
        "cancelled",
        "refused",
        "lapsed",
    ] {
        let until = if matches!(state, "overdue" | "lapsed") {
            PAST
        } else {
            FUTURE
        };
        let mut args = vec![
            "promise", "ship", "--id", state, "--by", "a", "--to", "b", "--until", until,
        ];
        if state == "conditional" {
            args.extend(["--on", "unknown"]);
        }
        if state == "expired" {
            args.extend(["--on", "cancelled"]);
        }
        scratch.run(&args).expect(0);
        if matches!(state, "released" | "cancelled" | "refused" | "lapsed") {
            scratch
                .run(&[
                    "resolve",
                    state,
                    &format!("--{state}"),
                    "--by",
                    "a",
                    "--reason",
                    "ended",
                ])
                .expect(0);
        }
    }
    let exported = scratch.run(&["export"]);
    exported.expect(0);
    for promise in exported.json()["promises"].as_array().unwrap() {
        let id = promise["id"].as_str().unwrap();
        assert_eq!(promise["state"], id);
        assert!(promise.get("on_time").is_none(), "{promise}");
        let shown = scratch.run(&["show", id, "--json"]);
        shown.expect(0);
        assert!(shown.json().get("on_time").is_none(), "{}", shown.stdout);
    }
    let jsonl = scratch.run(&["export", "--format", "jsonl"]);
    jsonl.expect(0);
    for line in jsonl.stdout.lines() {
        let promise: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(promise.get("on_time").is_none());
    }
}

#[test]
fn on_time_omits_unreadable_satisfaction_instants() {
    for field in ["ts", "until"] {
        let scratch = Scratch::new();
        let id = scratch.promise("ship", "a", "b", FUTURE);
        scratch
            .run(&["resolve", &id, "--satisfied", "--evidence", "sha:done"])
            .expect(0);
        scratch.rewrite(|_, event| {
            event.insert(field.into(), serde_json::json!("not-an-instant"));
        });
        for args in [
            vec!["show", &id, "--json"],
            vec!["show", &id],
            vec!["ls", "--all"],
            vec!["export"],
        ] {
            let run = scratch.run(&args);
            run.expect(0);
            assert!(run.stdout.contains(&id));
            assert!(!run.stdout.contains("satisfied ("));
        }
        let shown = scratch.run(&["show", &id, "--json"]).json();
        assert_eq!(shown["state"], "satisfied");
        assert!(shown.get("on_time").is_none());
        let exported = scratch.run(&["export"]).json();
        assert_eq!(exported["promises"][0]["id"], id);
        assert!(exported["promises"][0].get("on_time").is_none());
        assert_eq!(exported["summary"]["satisfied_unknown"], 1);
    }
}

#[test]
fn dependents_mark_only_moves_at_or_after_declaration() {
    let scratch = Scratch::new();
    let amended = "2020-01-02T00:00:00Z";
    for (id, declared, marked) in [
        ("before", PAST, true),
        ("equal", amended, false),
        ("offset", "2020-01-02T01:00:00+01:00", false),
        ("after", "2020-01-03T00:00:00Z", false),
    ] {
        scratch
            .run(&[
                "promise", "upstream", "--id", id, "--by", "a", "--to", "b", "--until", PAST,
                "--ts", PAST,
            ])
            .expect(0);
        // Append the amend before the dependent, even when the dependent's supplied
        // declaration time precedes it. Log order breaks equal-instant ties only.
        scratch
            .run(&["amend", id, "--until", FUTURE, "--ts", amended])
            .expect(0);
        let child = format!("{id}-child");
        scratch
            .run(&[
                "promise",
                "downstream",
                "--id",
                &child,
                "--by",
                "b",
                "--to",
                "c",
                "--until",
                FUTURE,
                "--on",
                id,
                "--ts",
                declared,
            ])
            .expect(0);
        // Keep the raw offset in the imported ledger: CLI timestamps normalize to UTC.
        scratch.rewrite(|_, event| {
            if event.get("id").and_then(|id| id.as_str()) == Some(&child) {
                event.insert("ts".into(), serde_json::json!(declared));
            }
        });
        let shown = scratch.run(&["show", id, "--json"]);
        shown.expect(0);
        let detail = shown.json();
        assert_eq!(
            detail["dependents"],
            serde_json::json!([{"id": child, "by":"b", "state":"conditional"}])
        );
        assert!(detail["horizons"][0]
            .get("moved_after_dependents")
            .is_none());
        assert_eq!(
            detail["horizons"][1].get("moved_after_dependents"),
            marked.then_some(&serde_json::Value::Bool(true)),
            "{id}"
        );
        let human = scratch.run(&["show", id]);
        human.expect(0);
        assert!(
            human
                .stdout
                .contains(&format!("    {child}  b  conditional")),
            "{}",
            human.stdout
        );
        assert_eq!(
            human.stdout.contains("(moved after dependents)"),
            marked,
            "{}",
            human.stdout
        );
        // CLI facts must not spill into the A2A binding, even for marked horizons.
        let a2a = scratch.run(&["a2a", "task", "--seat", "aaif", "--node", "box", id]);
        a2a.expect(0);
        let record = &a2a.json()[V1_KEY][0];
        assert!(record.get("dependents").is_none());
        assert!(record["horizons"][1]
            .get("moved_after_dependents")
            .is_none());
    }
    let exported = scratch.run(&["export", "--debtor", "a"]);
    exported.expect(0);
    let document = exported.json();
    assert_eq!(document["promises"].as_array().unwrap().len(), 4);
    let jsonl = scratch.run(&["export", "--format", "jsonl", "--debtor", "a"]);
    jsonl.expect(0);
    let lines: Vec<serde_json::Value> = jsonl
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(serde_json::json!(lines), document["promises"]);
    for row in document["promises"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        let shown = scratch.run(&["show", id, "--json"]).json();
        assert_eq!(
            row["dependents"], shown["dependents"],
            "filtered-out dependents remain visible"
        );
        assert_eq!(
            row["amendments"][0].get("moved_after_dependents"),
            shown["horizons"][1].get("moved_after_dependents")
        );
    }
}

#[test]
fn dependents_are_direct_and_include_resolved_promises() {
    let scratch = Scratch::new();
    for (id, on) in [
        ("A", None),
        ("B", Some("A")),
        ("C", Some("B")),
        ("D", Some("A")),
    ] {
        let mut args = vec![
            "promise", "ship", "--id", id, "--by", id, "--to", "reader", "--until", FUTURE, "--ts",
            PAST,
        ];
        if let Some(on) = on {
            args.extend(["--on", on]);
        }
        scratch.run(&args).expect(0);
    }
    scratch
        .run(&[
            "resolve",
            "B",
            "--satisfied",
            "--evidence",
            "sha:done",
            "--ts",
            PAST,
        ])
        .expect(0);
    scratch
        .run(&["amend", "A", "--until", FUTURE, "--ts", PAST])
        .expect(0);
    for (id, expected) in [
        (
            "A",
            serde_json::json!([{"id":"B", "by":"B", "state":"satisfied"}, {"id":"D", "by":"D", "state":"conditional"}]),
        ),
        (
            "B",
            serde_json::json!([{"id":"C", "by":"C", "state":"detached"}]),
        ),
    ] {
        let shown = scratch.run(&["show", id, "--json"]);
        shown.expect(0);
        assert_eq!(shown.json()["dependents"], expected);
    }
    let a = scratch.run(&["show", "A"]);
    a.expect(0);
    assert!(a.stdout.contains("    B  B  satisfied"));
    assert!(!a.stdout.contains("    C  C"));
    assert_eq!(
        scratch.run(&["show", "A", "--json"]).json()["horizons"][1]["moved_after_dependents"],
        true
    );
    // A leaf and a promise with no edges omit the list; their moves are unmarked.
    scratch
        .run(&["amend", "C", "--until", FUTURE, "--ts", PAST])
        .expect(0);
    scratch.promise("isolated", "alone", "reader", FUTURE);
    let exported = scratch.run(&["export"]);
    exported.expect(0);
    for row in exported.json()["promises"].as_array().unwrap() {
        let id = row["id"].as_str().unwrap();
        let shown = scratch.run(&["show", id, "--json"]);
        shown.expect(0);
        assert_eq!(row.get("dependents"), shown.json().get("dependents"));
        if !matches!(id, "A" | "B") {
            assert!(row.get("dependents").is_none());
            assert!(!scratch.run(&["show", id]).stdout.contains("dependents"));
        }
    }
    let leaf = scratch.run(&["show", "C", "--json"]).json();
    assert!(leaf["horizons"][1].get("moved_after_dependents").is_none());
}

#[test]
fn dependents_omit_unreadable_times_needed_for_move_facts() {
    for kind in ["promise", "amend"] {
        // A valid dependent must not hide an unknown one, in either log order.
        for children in [["bad", "good"], ["good", "bad"]] {
            let scratch = Scratch::new();
            scratch
                .run(&[
                    "promise", "upstream", "--id", "A", "--by", "a", "--to", "b", "--until",
                    FUTURE, "--ts", PAST,
                ])
                .expect(0);
            for child in children {
                scratch
                    .run(&[
                        "promise",
                        "downstream",
                        "--id",
                        child,
                        "--by",
                        "b",
                        "--to",
                        "c",
                        "--until",
                        FUTURE,
                        "--on",
                        "A",
                        "--ts",
                        PAST,
                    ])
                    .expect(0);
            }
            for reason in ["first", "second"] {
                scratch
                    .run(&[
                        "amend",
                        "A",
                        "--until",
                        FUTURE,
                        "--reason",
                        reason,
                        "--ts",
                        "2020-01-02T00:00:00Z",
                    ])
                    .expect(0);
            }
            // Positive control: both amends were known to follow dependents.
            let known = scratch.run(&["show", "A", "--json"]).json();
            for index in [1, 2] {
                assert_eq!(known["horizons"][index]["moved_after_dependents"], true);
            }
            scratch.rewrite(|_, event| {
                if (kind == "promise" && event.get("id").and_then(|v| v.as_str()) == Some("bad"))
                    || (kind == "amend"
                        && event.get("reason").and_then(|v| v.as_str()) == Some("first"))
                {
                    event.insert("ts".into(), serde_json::json!("not-an-instant"));
                }
            });
            let before = scratch.lines();
            for args in [
                vec!["show", "A", "--json"],
                vec!["show", "A"],
                vec!["show", "A", "--waiters"],
                vec!["show", "A", "--waiters", "--json"],
                vec!["ls", "--all"],
                vec!["ls", "--all", "--tree"],
                vec!["ls", "--all", "--json"],
                vec!["ls", "--all", "--tree", "--json"],
                vec!["export"],
                vec!["export", "--format", "jsonl"],
            ] {
                let run = scratch.run(&args);
                run.expect(0);
                for child in children {
                    assert!(run.stdout.contains(child), "{}", run.stdout);
                }
            }
            let shown = scratch.run(&["show", "A", "--json"]).json();
            assert_eq!(shown["id"], "A");
            assert!(shown["horizons"][1].get("moved_after_dependents").is_none());
            assert_eq!(
                shown["horizons"][2].get("moved_after_dependents"),
                (kind == "amend").then_some(&serde_json::Value::Bool(true))
            );
            let exported = scratch.run(&["export"]).json();
            let rows = exported["promises"].as_array().unwrap();
            assert_eq!(rows.len(), 3);
            let root = rows.iter().find(|row| row["id"] == "A").unwrap();
            assert!(root["amendments"][0]
                .get("moved_after_dependents")
                .is_none());
            let jsonl = scratch.run(&["export", "--format", "jsonl"]);
            let lines: Vec<serde_json::Value> = jsonl
                .stdout
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(serde_json::json!(lines), exported["promises"]);
            let human = scratch.run(&["show", "A"]);
            assert_eq!(
                human.stdout.matches("(moved after dependents)").count(),
                usize::from(kind == "amend")
            );
            assert_eq!(scratch.lines(), before);
        }
    }
}

#[test]
fn dependents_equal_instants_use_each_amends_log_position() {
    for declared in [PAST, "2020-01-01T01:00:00+01:00"] {
        let scratch = Scratch::new();
        scratch
            .run(&[
                "promise", "upstream", "--id", "A", "--by", "a", "--to", "b", "--until", FUTURE,
                "--ts", PAST,
            ])
            .expect(0);
        scratch
            .run(&["amend", "A", "--until", FUTURE, "--ts", PAST])
            .expect(0);
        scratch
            .run(&[
                "promise",
                "downstream",
                "--id",
                "B",
                "--by",
                "b",
                "--to",
                "c",
                "--on",
                "A",
                "--until",
                FUTURE,
                "--ts",
                declared,
            ])
            .expect(0);
        scratch
            .run(&["amend", "A", "--until", FUTURE, "--ts", PAST])
            .expect(0);
        scratch.rewrite(|_, event| {
            if event.get("id").and_then(|v| v.as_str()) == Some("B") {
                event.insert("ts".into(), serde_json::json!(declared));
            }
        });
        let shown = scratch.run(&["show", "A", "--json"]).json();
        assert!(shown["horizons"][1].get("moved_after_dependents").is_none());
        assert_eq!(shown["horizons"][2]["moved_after_dependents"], true);
        let exported = scratch.run(&["export"]).json();
        let root = exported["promises"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "A")
            .unwrap();
        assert!(root["amendments"][0]
            .get("moved_after_dependents")
            .is_none());
        assert_eq!(root["amendments"][1]["moved_after_dependents"], true);
    }
}

#[test]
fn dependents_exclude_self_links_without_rejecting_declarations() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise", "self", "--id", "S", "--on", "S", "--by", "a", "--to", "b", "--until",
            FUTURE, "--ts", PAST,
        ])
        .expect(0);
    scratch
        .run(&["amend", "S", "--until", FUTURE, "--ts", PAST])
        .expect(0);
    let shown = scratch.run(&["show", "S", "--json"]).json();
    assert_eq!(shown["on"], "S");
    assert!(shown.get("dependents").is_none());
    assert!(shown["horizons"][1].get("moved_after_dependents").is_none());
    let human = scratch.run(&["show", "S"]);
    human.expect(0);
    assert!(!human.stdout.contains("dependents"));
    let export = scratch.run(&["export"]).json();
    assert!(export["promises"][0].get("dependents").is_none());
    assert!(export["promises"][0]["amendments"][0]
        .get("moved_after_dependents")
        .is_none());
    // An actual child still appears and marks a later amend.
    scratch
        .run(&[
            "promise", "child", "--id", "C", "--on", "S", "--by", "b", "--to", "c", "--until",
            FUTURE, "--ts", PAST,
        ])
        .expect(0);
    scratch
        .run(&["amend", "S", "--until", FUTURE, "--ts", PAST])
        .expect(0);
    let shown = scratch.run(&["show", "S", "--json"]).json();
    assert_eq!(
        shown["dependents"],
        serde_json::json!([{"id":"C", "by":"b", "state":"conditional"}])
    );
    assert!(shown["horizons"][1].get("moved_after_dependents").is_none());
    assert_eq!(shown["horizons"][2]["moved_after_dependents"], true);
}

#[test]
fn on_time_unreadable_ls_all_exits_zero_and_keeps_every_row() {
    for field in ["ts", "until"] {
        let scratch = Scratch::new();
        for id in ["unknown", "early", "late", "open"] {
            scratch
                .run(&[
                    "promise",
                    "ship",
                    "--id",
                    id,
                    "--by",
                    "a",
                    "--to",
                    "b",
                    "--until",
                    "2020-01-02T00:00:00Z",
                    "--ts",
                    PAST,
                ])
                .expect(0);
            if id != "open" {
                let at = if id == "late" {
                    "2020-01-03T00:00:00Z"
                } else {
                    PAST
                };
                scratch
                    .run(&[
                        "resolve",
                        id,
                        "--satisfied",
                        "--evidence",
                        "done",
                        "--ts",
                        at,
                    ])
                    .expect(0);
            }
        }
        scratch.rewrite(|_, event| {
            if event.get("id").and_then(|id| id.as_str()) == Some("unknown") {
                event.insert("on".into(), serde_json::json!("open"));
            }
            if (field == "ts" && event["type"] == "resolve" && event["promise"] == "unknown")
                || (field == "until"
                    && event.get("id").and_then(|id| id.as_str()) == Some("unknown"))
            {
                event.insert(field.into(), serde_json::json!("not-an-instant"));
            }
        });
        let before = scratch.lines();
        for args in [
            vec!["ls", "--all"],
            vec!["ls", "--all", "--tree"],
            vec!["ls", "--all", "--json"],
            vec!["ls", "--all", "--tree", "--json"],
            vec!["export"],
            vec!["export", "--format", "jsonl"],
        ] {
            let run = scratch.run(&args);
            run.expect(0);
            for id in ["unknown", "early", "late", "open"] {
                assert!(run.stdout.contains(id), "{args:?}: {}", run.stdout);
            }
        }
        for args in [
            vec!["ls", "--state", "satisfied"],
            vec!["ls", "--state", "satisfied", "--tree"],
            vec!["ls", "--state", "satisfied", "--json"],
            vec!["ls", "--state", "satisfied", "--tree", "--json"],
            vec!["show", "open", "--waiters"],
            vec!["show", "open", "--waiters", "--json"],
        ] {
            let run = scratch.run(&args);
            run.expect(0);
            assert!(run.stdout.contains("unknown"));
        }
        scratch.run(&["ls"]).expect(0);
        scratch.run(&["ls", "--tree"]).expect(0);
        let exported = scratch.run(&["export"]).json();
        let summary = &exported["summary"];
        assert_eq!(summary["satisfied_on_time"], 1);
        assert_eq!(summary["satisfied_late"], 1);
        assert_eq!(summary["satisfied_unknown"], 1);
        assert_eq!(summary["states"]["satisfied"], 3);
        let rows = exported["promises"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        let unknown = rows.iter().find(|row| row["id"] == "unknown").unwrap();
        assert!(unknown.get("on_time").is_none());
        assert_eq!(unknown["state"], "satisfied");
        assert_eq!(scratch.lines(), before);
    }
}

#[test]
fn on_time_corrected_back_months_later_keeps_winning_resolve_instant() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise",
            "ship",
            "--id",
            "P",
            "--by",
            "a",
            "--to",
            "b",
            "--until",
            "2020-01-10T00:00:00Z",
            "--ts",
            PAST,
        ])
        .expect(0);
    scratch
        .run(&[
            "resolve",
            "P",
            "--satisfied",
            "--evidence",
            "done",
            "--ts",
            "2020-01-05T00:00:00Z",
        ])
        .expect(0);
    assert_eq!(
        scratch.run(&["show", "P", "--json"]).json()["on_time"],
        true
    );
    scratch
        .run(&[
            "correct",
            "P",
            "--as",
            "cancelled",
            "--by",
            "a",
            "--reason",
            "mislabelled",
            "--ts",
            "2020-02-01T00:00:00Z",
        ])
        .expect(0);
    assert!(scratch
        .run(&["show", "P", "--json"])
        .json()
        .get("on_time")
        .is_none());
    scratch
        .run(&[
            "correct",
            "P",
            "--as",
            "satisfied",
            "--by",
            "a",
            "--reason",
            "original was right",
            "--evidence",
            "done",
            "--ts",
            "2020-04-01T00:00:00Z",
        ])
        .expect(0);
    assert_eq!(
        scratch.run(&["show", "P", "--json"]).json()["on_time"],
        true
    );
    let export = scratch.run(&["export"]).json();
    assert_eq!(export["promises"][0]["on_time"], true);
    assert_eq!(
        export["promises"][0]["resolution"]["at"],
        "2020-01-05T00:00:00Z"
    );
    scratch.rewrite(|_, event| {
        if event["type"] == "correct" {
            event.insert("ts".into(), serde_json::json!("not-an-instant"));
        }
    });
    assert_eq!(
        scratch.run(&["show", "P", "--json"]).json()["on_time"],
        true
    );
}

// ------------------------------------------------------------------ within

/// X is satisfied at 2020-01-10T00:00:00Z, so `--within 24h` puts the relative
/// horizon at 2020-01-11T00:00:00Z.
const X_SATISFIED_AT: &str = "2020-01-10T00:00:00Z";
const X_PLUS_24H: &str = "2020-01-11T00:00:00Z";

/// An antecedent `X` (still open) and a dependent `Y` on it with `--within`.
fn within_pair(scratch: &Scratch, until: &str, within: &str) {
    scratch
        .run(&[
            "promise", "land X", "--id", "X", "--by", "a", "--to", "b", "--until", FUTURE, "--ts",
            PAST,
        ])
        .expect(0);
    scratch
        .run(&[
            "promise", "then Y", "--id", "Y", "--by", "a", "--to", "b", "--on", "X", "--within",
            within, "--until", until, "--ts", PAST,
        ])
        .expect(0);
}

fn satisfy_x(scratch: &Scratch, at: &str) {
    scratch
        .run(&[
            "resolve",
            "X",
            "--satisfied",
            "--evidence",
            "sha:x",
            "--ts",
            at,
        ])
        .expect(0);
}

fn export_row<'a>(document: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    document["promises"]
        .as_array()
        .expect("promises")
        .iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("{id} missing from the export"))
}

#[test]
fn within_dependent_is_conditional_not_overdue_and_has_no_computed_until_before_x_resolves() {
    let scratch = Scratch::new();
    // `until` is long past. Today's dependent stays conditional past its until; a
    // dependent with `within` must do exactly the same.
    within_pair(&scratch, "2020-01-02T00:00:00Z", "24h");
    scratch
        .run(&[
            "promise",
            "plain",
            "--id",
            "Z",
            "--by",
            "a",
            "--to",
            "b",
            "--on",
            "X",
            "--until",
            "2020-01-02T00:00:00Z",
            "--ts",
            PAST,
        ])
        .expect(0);
    assert_eq!(state_of(&scratch, "Z"), "conditional");
    assert_eq!(state_of(&scratch, "Y"), "conditional");
    let shown = scratch.run(&["show", "Y", "--json"]);
    shown.expect(0);
    assert_eq!(shown.json()["within"], "P1D");
    assert!(
        shown.json().get("effective_until").is_none(),
        "{}",
        shown.stdout
    );
    let text = scratch.run(&["show", "Y"]);
    assert!(text.stdout.contains("within       P1D"), "{}", text.stdout);
    assert!(!text.stdout.contains("effective"), "{}", text.stdout);
    let exported = scratch.run(&["export"]).json();
    let row = export_row(&exported, "Y");
    assert_eq!(row["within"], "P1D");
    assert!(row.get("effective_until").is_none(), "{row}");
}

#[test]
fn within_horizon_is_x_plus_within_when_earlier_than_until() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["effective_until"], X_PLUS_24H);
    // The outer bound and the duration are still the record's.
    assert_eq!(shown["until"], "2020-02-01T00:00:00Z");
    assert_eq!(shown["within"], "P1D");
    let text = scratch.run(&["show", "Y"]);
    assert!(
        text.stdout.contains(&format!("effective    {X_PLUS_24H}")),
        "{}",
        text.stdout
    );
    let exported = scratch.run(&["export"]).json();
    assert_eq!(export_row(&exported, "Y")["effective_until"], X_PLUS_24H);
    assert_eq!(export_row(&exported, "Y")["within"], "P1D");
    // The relative horizon passed years ago: overdue, though `until` has not.
    assert_eq!(state_of(&scratch, "Y"), "overdue");
}

#[test]
fn within_horizon_is_until_when_until_is_earlier() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-01-10T12:00:00Z", "2d");
    satisfy_x(&scratch, X_SATISFIED_AT);
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["effective_until"], "2020-01-10T12:00:00Z");
    assert_eq!(shown["within"], "P2D");
    assert_eq!(state_of(&scratch, "Y"), "overdue");
}

#[test]
fn within_is_not_overdue_while_the_relative_horizon_is_ahead() {
    let scratch = Scratch::new();
    within_pair(&scratch, FUTURE, "3650d");
    // X satisfied now: the horizon is ten years out, `until` is far later.
    scratch
        .run(&["resolve", "X", "--satisfied", "--evidence", "sha:x"])
        .expect(0);
    assert_eq!(state_of(&scratch, "Y"), "detached");
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    let effective = shown["effective_until"].as_str().expect("an instant");
    assert!(effective > "2030", "{effective}");
    assert!(effective < FUTURE, "{effective}");
}

#[test]
fn within_satisfied_before_the_horizon_is_on_time_and_after_it_is_late() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    scratch
        .run(&[
            "promise",
            "also Y",
            "--id",
            "Y2",
            "--by",
            "a",
            "--to",
            "b",
            "--on",
            "X",
            "--within",
            "24h",
            "--until",
            "2020-02-01T00:00:00Z",
            "--ts",
            PAST,
        ])
        .expect(0);
    satisfy_x(&scratch, X_SATISFIED_AT);
    for (id, at) in [
        ("Y", "2020-01-10T23:00:00Z"),
        ("Y2", "2020-01-12T00:00:00Z"),
    ] {
        scratch
            .run(&[
                "resolve",
                id,
                "--satisfied",
                "--evidence",
                "sha:y",
                "--ts",
                at,
            ])
            .expect(0);
    }
    assert_eq!(
        scratch.run(&["show", "Y", "--json"]).json()["on_time"],
        true
    );
    // Inside `until` (2020-02-01) but after X + 24h: late.
    assert_eq!(
        scratch.run(&["show", "Y2", "--json"]).json()["on_time"],
        false
    );
    let exported = scratch.run(&["export"]).json();
    assert_eq!(export_row(&exported, "Y")["on_time"], true);
    assert_eq!(export_row(&exported, "Y2")["on_time"], false);
}

#[test]
fn within_dependent_may_lapse_once_the_relative_horizon_has_passed() {
    let scratch = Scratch::new();
    within_pair(&scratch, FUTURE, "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    // `until` is 2099, but the horizon the promise is judged against is 2020-01-11.
    scratch
        .run(&["resolve", "Y", "--lapsed", "--by", "creditor"])
        .expect(0);
    assert_eq!(state_of(&scratch, "Y"), "lapsed");
}

#[test]
fn within_dependent_expires_when_x_is_cancelled_released_refused_or_lapses_or_expires() {
    for how in ["cancelled", "released", "refused", "lapsed", "expired"] {
        let scratch = Scratch::new();
        scratch
            .run(&[
                "promise", "root", "--id", "W", "--by", "a", "--to", "b", "--until", PAST, "--ts",
                PAST,
            ])
            .expect(0);
        scratch
            .run(&[
                "promise", "land X", "--id", "X", "--by", "a", "--to", "b", "--on", "W", "--until",
                PAST, "--ts", PAST,
            ])
            .expect(0);
        scratch
            .run(&[
                "promise", "then Y", "--id", "Y", "--by", "a", "--to", "b", "--on", "X",
                "--within", "24h", "--until", FUTURE, "--ts", PAST,
            ])
            .expect(0);
        match how {
            "cancelled" => scratch.run(&["resolve", "X", "--cancelled", "--reason", "no"]),
            "released" => scratch.run(&["resolve", "X", "--released"]),
            "refused" => scratch.run(&["resolve", "X", "--refused", "--by", "a", "--reason", "no"]),
            "lapsed" => {
                // Lapsing needs an owed promise past its horizon: end W first.
                scratch
                    .run(&["resolve", "W", "--satisfied", "--evidence", "sha:w"])
                    .expect(0);
                scratch.run(&["resolve", "X", "--lapsed", "--by", "creditor"])
            }
            _ => scratch.run(&["resolve", "W", "--cancelled", "--reason", "no"]),
        }
        .expect(0);
        assert_eq!(state_of(&scratch, "Y"), "expired", "{how}");
        let shown = scratch.run(&["show", "Y", "--json"]).json();
        assert!(shown.get("effective_until").is_none(), "{how}: {shown}");
    }
}

#[test]
fn within_without_on_is_a_usage_error_and_appends_nothing() {
    let scratch = Scratch::new();
    let run = scratch.run(&[
        "promise", "x", "--by", "a", "--to", "b", "--until", FUTURE, "--within", "24h",
    ]);
    run.expect(2);
    assert!(run.stderr.contains("--on"), "{}", run.stderr);
    assert!(scratch.lines().is_empty(), "nothing may be appended");
}

#[test]
fn within_zero_negative_and_unknown_units_are_usage_errors_and_append_nothing() {
    let scratch = Scratch::new();
    for bad in [
        "--within=0h",
        "--within=-1h",
        "--within=3x",
        "--within=P1M",
        "--within=24",
    ] {
        let run = scratch.run(&[
            "promise", "x", "--by", "a", "--to", "b", "--on", "X", "--until", FUTURE, bad,
        ]);
        run.expect(2);
        assert!(run.stderr.contains("--within"), "{bad}: {}", run.stderr);
        assert!(scratch.lines().is_empty(), "{bad}: nothing may be appended");
    }
}

#[test]
fn within_in_a_stdin_record_stores_the_iso_form_and_obeys_the_same_checks() {
    let scratch = Scratch::new();
    let record = |on: &str, within: &str| {
        format!(
            r#"{{"id":"Y","promise":"then Y","by":"a","to":"b","until":"{FUTURE}"{on},"within":"{within}"}}"#
        )
    };
    for (on, within) in [
        ("", "24h"),
        (r#","on":"X""#, "0h"),
        (r#","on":"X""#, "-1h"),
        (r#","on":"X""#, "3x"),
    ] {
        scratch.feed(&["promise"], &record(on, within)).expect(2);
        assert!(
            scratch.lines().is_empty(),
            "{on} {within}: nothing appended"
        );
    }
    scratch
        .feed(&["promise"], &record(r#","on":"X""#, "24h"))
        .expect(0);
    assert_eq!(scratch.events()[0]["within"], "P1D");
    // A flag beside a stdin record is refused rather than silently dropped.
    let both = Scratch::new();
    both.feed(
        &["promise", "--within", "24h"],
        &record(r#","on":"X""#, "PT1H"),
    )
    .expect(2);
    assert!(both.lines().is_empty());
}

#[test]
fn within_record_key_sits_after_until_and_is_absent_when_not_given() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "45m");
    let lines = scratch.lines();
    assert!(
        lines[1].contains(r#""on":"X","until":"2020-02-01T00:00:00Z","within":"PT45M"}"#),
        "{}",
        lines[1]
    );
    assert!(!lines[0].contains("within"), "{}", lines[0]);
}

#[test]
fn amend_moves_until_only_and_within_stays() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    // An outer bound earlier than X + 24h wins.
    let earlier = scratch.run(&[
        "amend",
        "Y",
        "--until",
        "2020-01-10T06:00:00Z",
        "--ts",
        "2020-01-10T01:00:00Z",
    ]);
    assert_eq!(earlier.expect(0).stderr, "");
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["effective_until"], "2020-01-10T06:00:00Z");
    assert_eq!(shown["within"], "P1D");
    // Moved later again: the relative horizon is the earlier one once more.
    let later = scratch.run(&[
        "amend",
        "Y",
        "--until",
        "2020-03-01T00:00:00Z",
        "--ts",
        "2020-01-10T02:00:00Z",
    ]);
    assert_eq!(later.expect(0).stderr, "");
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["until"], "2020-03-01T00:00:00Z");
    assert_eq!(shown["effective_until"], X_PLUS_24H);
    assert_eq!(shown["within"], "P1D");
    let unchanged = scratch.run(&["amend", "Y", "--until", FUTURE]);
    assert_eq!(unchanged.expect(0).stderr.trim(), AMEND_WARNING);
}

/// The reads a ledger without any `within` must print exactly as 0.6.0 did.
const NO_WITHIN_READS: &[&str] = &[
    "ls --all",
    "ls --all --json",
    "ls --tree",
    "ls --tree --json",
    "show Y",
    "show Y --json",
    "a2a task Y --ext v0 --now 2030-01-01T00:00:00Z",
    "a2a task Y --ext v1 --seat s --node n --now 2030-01-01T00:00:00Z",
];

#[test]
fn ledger_without_within_reads_byte_identical_to_the_fixture_captured_from_main() {
    // tests/fixtures/no-within-reads.txt was captured from a build of main (aea5fd3,
    // before `within` existed) over exactly this ledger: stdout, stderr and exit code of
    // every command above, so any new key, column or line makes this go red.
    let scratch = Scratch::new();
    for args in [
        [
            "promise", "land X", "--id", "X", "--by", "a", "--to", "b", "--until", FUTURE, "--ts",
            PAST,
        ]
        .as_slice(),
        &[
            "promise", "then Y", "--id", "Y", "--by", "a", "--to", "b", "--on", "X", "--until",
            FUTURE, "--ts", PAST,
        ],
        &[
            "promise",
            "late Z",
            "--id",
            "Z",
            "--by",
            "a",
            "--to",
            "b",
            "--until",
            "2020-02-01T00:00:00Z",
            "--ts",
            PAST,
        ],
    ] {
        scratch.run(args).expect(0);
    }
    satisfy_x(&scratch, X_SATISFIED_AT);
    let mut transcript = String::new();
    for line in NO_WITHIN_READS {
        let args: Vec<&str> = line.split(' ').collect();
        let run = scratch.run(&args);
        transcript.push_str(&format!("=== {line}\n"));
        transcript.push_str(&run.stdout);
        transcript.push_str(&run.stderr);
        transcript.push_str(&format!("rc={}\n", run.code));
    }
    assert_eq!(transcript, include_str!("fixtures/no-within-reads.txt"));
}

/// A dependent declared (at the real "now") after X was satisfied long ago.
fn born_after_satisfaction(scratch: &Scratch) {
    scratch
        .run(&[
            "promise", "land X", "--id", "X", "--by", "a", "--to", "b", "--until", FUTURE, "--ts",
            PAST,
        ])
        .expect(0);
    satisfy_x(scratch, X_SATISFIED_AT);
    scratch
        .run(&[
            "promise", "then Y", "--id", "Y", "--by", "a", "--to", "b", "--on", "X", "--within",
            "24h", "--until", FUTURE,
        ])
        .expect(0);
}

fn plus_24h(ts: &str) -> String {
    let at: jiff::Timestamp = ts.parse().expect("an instant");
    at.checked_add(jiff::SignedDuration::from_hours(24))
        .expect("in range")
        .to_string()
}

#[test]
fn within_declared_after_x_was_satisfied_is_not_born_overdue_and_gets_its_full_within() {
    let scratch = Scratch::new();
    born_after_satisfaction(&scratch);
    // X was satisfied in 2020; counting from there would make Y overdue at birth.
    assert_eq!(state_of(&scratch, "Y"), "detached");
    let declared = scratch.events()[2]["ts"].as_str().unwrap().to_string();
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["effective_until"], plus_24h(&declared));
}

#[test]
fn within_clock_restarts_at_a_correct_that_turns_x_satisfied() {
    let scratch = Scratch::new();
    scratch
        .run(&[
            "promise", "land X", "--id", "X", "--by", "a", "--to", "b", "--until", PAST, "--ts",
            PAST,
        ])
        .expect(0);
    scratch
        .run(&[
            "promise", "then Y", "--id", "Y", "--by", "a", "--to", "b", "--on", "X", "--within",
            "24h", "--until", FUTURE, "--ts", PAST,
        ])
        .expect(0);
    scratch
        .run(&["resolve", "X", "--lapsed", "--by", "observer"])
        .expect(0);
    assert_eq!(state_of(&scratch, "Y"), "expired");
    scratch
        .run(&[
            "correct",
            "X",
            "--as",
            "satisfied",
            "--evidence",
            "sha:done",
            "--reason",
            "it did land",
            "--by",
            "observer",
        ])
        .expect(0);
    // Owed from the correction on, with the full 24h still ahead.
    assert_eq!(state_of(&scratch, "Y"), "detached");
    let corrected = scratch.events().last().unwrap()["ts"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = scratch.run(&["show", "Y", "--json"]).json();
    assert_eq!(shown["effective_until"], plus_24h(&corrected));
}

const AMEND_WARNING: &str = "pinki: warning: Y's horizon is set by its antecedent \
                             (t0 + within = 2020-01-11T00:00:00Z); a later --until does not extend it.";

#[test]
fn amend_warns_once_when_the_relative_horizon_binds_and_a_later_until_changes_nothing() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    let before = scratch.lines().len();
    let run = scratch.run(&["amend", "Y", "--until", "2020-03-01T00:00:00Z"]);
    run.expect(0);
    assert_eq!(scratch.lines().len(), before + 1, "the amend still appends");
    assert_eq!(
        run.stderr
            .lines()
            .filter(|line| line.contains("set by its antecedent"))
            .collect::<Vec<_>>(),
        [AMEND_WARNING],
        "{}",
        run.stderr
    );
    assert_eq!(state_of(&scratch, "Y"), "overdue");
}

#[test]
fn amend_does_not_warn_while_x_is_not_satisfied() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    let run = scratch.run(&["amend", "Y", "--until", "2020-03-01T00:00:00Z"]);
    run.expect(0);
    assert!(
        !run.stderr.contains("set by its antecedent"),
        "{}",
        run.stderr
    );
}

#[test]
fn amend_does_not_warn_when_the_new_until_is_the_binding_one() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(&scratch, X_SATISFIED_AT);
    // 2020-01-10T06:00 is earlier than X + 24h: the amend is what binds.
    let run = scratch.run(&["amend", "Y", "--until", "2020-01-10T06:00:00Z"]);
    run.expect(0);
    assert!(
        !run.stderr.contains("set by its antecedent"),
        "{}",
        run.stderr
    );
}

#[test]
fn within_is_stored_in_one_canonical_form_and_odd_spellings_are_usage_errors() {
    for (given, stored) in [
        ("1w", "P7D"),
        ("P1W", "P7D"),
        ("PT007H", "PT7H"),
        ("PT24H0M0S", "P1D"),
        ("PT86400S", "P1D"),
        ("90m", "PT90M"),
        ("45s", "PT45S"),
        ("3650d", "P3650D"),
    ] {
        let scratch = Scratch::new();
        scratch
            .run(&[
                "promise", "x", "--by", "a", "--to", "b", "--on", "X", "--until", FUTURE,
                "--within", given,
            ])
            .expect(0);
        assert_eq!(scratch.events()[0]["within"], stored, "{given}");
    }
    for bad in [
        "PT1.5H",
        "PT1,5H",
        "3651d",
        "P3651D",
        "PT175307616H",
        "P7304484D",
    ] {
        let scratch = Scratch::new();
        let run = scratch.run(&[
            "promise", "x", "--by", "a", "--to", "b", "--on", "X", "--until", FUTURE, "--within",
            bad,
        ]);
        run.expect(2);
        assert!(run.stderr.contains("--within"), "{bad}: {}", run.stderr);
        assert!(scratch.lines().is_empty(), "{bad}: nothing may be appended");
    }
    // The stdin record goes through the same check and the same canonical form.
    let scratch = Scratch::new();
    let record = format!(
        r#"{{"id":"Y","promise":"then Y","by":"a","to":"b","until":"{FUTURE}","on":"X","within":"PT24H0M0S"}}"#
    );
    scratch.feed(&["promise"], &record).expect(0);
    assert_eq!(scratch.events()[0]["within"], "P1D");
}

/// A satisfied X and a dependent Y whose relative horizon (2020-01-11) is earlier than
/// its `until` (2020-02-01), so Y reads overdue beside a future-looking outer bound.
fn overdue_beside_a_later_until(scratch: &Scratch) {
    within_pair(scratch, "2020-02-01T00:00:00Z", "24h");
    satisfy_x(scratch, X_SATISFIED_AT);
}

#[test]
fn ls_json_and_tree_json_rows_carry_effective_until_once_known() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    // Not known yet: absent from every row.
    for args in [
        vec!["ls", "--all", "--json"],
        vec!["ls", "--tree", "--json"],
    ] {
        let run = scratch.run(&args);
        run.expect(0);
        assert!(!run.stdout.contains("effective_until"), "{}", run.stdout);
    }
    satisfy_x(&scratch, X_SATISFIED_AT);
    let rows = scratch.run(&["ls", "--all", "--json"]).json();
    let y = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "Y")
        .unwrap();
    assert_eq!(y["state"], "overdue");
    assert_eq!(y["until"], "2020-02-01T00:00:00Z");
    assert_eq!(y["effective_until"], X_PLUS_24H);
    let x = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "X")
        .unwrap();
    assert!(x.get("effective_until").is_none(), "{x}");
    let tree = scratch.run(&["ls", "--tree", "--all", "--json"]).json();
    assert_eq!(tree[0]["children"][0]["id"], "Y");
    assert_eq!(tree[0]["children"][0]["effective_until"], X_PLUS_24H);
}

#[test]
fn ls_text_and_tree_show_the_effective_horizon_after_the_until() {
    let scratch = Scratch::new();
    overdue_beside_a_later_until(&scratch);
    let suffix = "2020-02-01T00:00:00Z (effective 2020-01-11T00:00:00Z)";
    for args in [vec!["ls", "--all"], vec!["ls", "--tree", "--all"]] {
        let run = scratch.run(&args);
        run.expect(0);
        let line = run
            .stdout
            .lines()
            .find(|line| line.trim_start().starts_with("Y "))
            .unwrap_or_else(|| panic!("no Y row:\n{}", run.stdout));
        assert!(line.contains(suffix), "{line}");
        // X has no `within`: its row stays plain.
        assert!(
            !run.stdout
                .lines()
                .filter(|l| l.trim_start().starts_with("X "))
                .any(|l| l.contains("effective")),
            "{}",
            run.stdout
        );
    }
}

#[test]
fn a2a_blocks_carry_effective_until_beside_state_and_not_inside_the_record() {
    let scratch = Scratch::new();
    within_pair(&scratch, "2020-02-01T00:00:00Z", "24h");
    let v0_key = "https://github.com/azigler/pinki/ext/promise/v0/promise";
    let v1_key = "https://github.com/azigler/pinki/ext/promise/v1/promises";
    let v1_args = [
        "a2a", "task", "Y", "--ext", "v1", "--seat", "s", "--node", "n",
    ];
    // Before X is satisfied: no computed horizon in either block.
    for args in [vec!["a2a", "task", "Y", "--ext", "v0"], v1_args.to_vec()] {
        let run = scratch.run(&args);
        run.expect(0);
        assert!(!run.stdout.contains("effective_until"), "{}", run.stdout);
    }
    satisfy_x(&scratch, X_SATISFIED_AT);
    let v0 = scratch.run(&["a2a", "task", "Y", "--ext", "v0"]).json();
    let v1 = scratch.run(&v1_args).json();
    for block in [&v0[v0_key], &v1[v1_key][0]] {
        assert_eq!(block["state"], "overdue");
        assert_eq!(block["effective_until"], X_PLUS_24H, "{block}");
        assert_eq!(block["until"], "2020-02-01T00:00:00Z");
        assert_eq!(block["within"], "P1D");
    }
}

#[test]
fn show_json_and_export_still_carry_effective_until() {
    let scratch = Scratch::new();
    overdue_beside_a_later_until(&scratch);
    assert_eq!(
        scratch.run(&["show", "Y", "--json"]).json()["effective_until"],
        X_PLUS_24H
    );
    let exported = scratch.run(&["export"]).json();
    assert_eq!(export_row(&exported, "Y")["effective_until"], X_PLUS_24H);
}

// ------------------------------------------------------------ interrupted writes

const DECLARE: &[&str] = &[
    "promise", "café", "--id", "shared", "--by", "debtor", "--to", "creditor", "--until", FUTURE,
    "--ts", PAST,
];

fn expect_torn(run: &Run, path: &Path, line: usize) {
    run.expect(0);
    assert!(
        run.stderr.contains(&path.display().to_string()),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains(&format!("line {line}")),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("torn"), "{}", run.stderr);
}

#[test]
fn every_byte_cut() {
    let scratch = Scratch::new();
    let path = scratch.ledger();
    scratch.run(DECLARE).expect(0);
    let event = fs::read(&path).unwrap();
    assert!(!event.is_ascii());
    fs::write(&path, FIXED_LEDGER).unwrap();
    let list = ["ls", "--all", "--json"];
    let normal = scratch.run(&list);
    normal.expect(0);
    let receipt = scratch.run(DECLARE);
    receipt.expect(0);
    let complete = scratch.run(&list);
    complete.expect(0);
    // Zero bytes means no line. Only the final LF missing means a whole event.
    for cut in 0..event.len() {
        let before = [FIXED_LEDGER.as_bytes(), &event[..cut]].concat();
        fs::write(&path, &before).unwrap();
        let read = scratch.run(&list);
        read.expect(0);
        if cut == event.len() - 1 {
            assert_eq!(read.stdout, complete.stdout);
            assert!(read.stderr.is_empty());
            scratch.run(DECLARE).expect(1);
            continue;
        }
        assert_eq!(read.stdout, normal.stdout);
        let write = scratch.run(DECLARE);
        let after = fs::read(&path).unwrap();
        assert!(
            after.starts_with(&before) && after.ends_with(&event),
            "cut {cut}"
        );
        let reread = scratch.run(&list);
        for run in [&read, &write, &reread] {
            run.expect(0);
            if cut > 0 {
                expect_torn(run, &path, 4);
            } else {
                assert!(run.stderr.is_empty());
            }
        }
        assert_eq!(write.stdout, receipt.stdout);
        assert_eq!(reread.stdout, complete.stdout);
    }
}

#[test]
fn damage_stays_visible() {
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    let args = [
        "a2a", "task", "--node", "example", "--seat", "reader", "a", "--now", FIXED_NOW,
    ];
    fs::write(&path, FIXED_LEDGER).unwrap();
    let clean = scratch.run(&args);
    clean.expect(0);
    let torn = [FIXED_LEDGER.as_bytes(), b"{\"text\":\"\xc3"].concat();
    fs::write(&path, &torn).unwrap();
    let read = scratch.run(&args);
    expect_torn(&read, &path, 4);
    assert_eq!(read.stdout, clean.stdout);
    expect_torn(&scratch.run(DECLARE), &path, 4);
    let mut bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(&torn));
    let marker = &bytes[torn.len()..];
    assert_eq!(marker[0], 0x1f);
    assert!(marker.starts_with(b"\x1fpinki-torn-sha256:"));
    let refs = v1_refs(&scratch, "example", &["shared"]);
    let last = bytes.split_inclusive(|&b| b == b'\n').next_back().unwrap();
    assert_eq!(
        refs[0].1,
        format!("example:sha256:{:x}", Sha256::digest(last))
    );
    // Editing a previously marked fragment invalidates its marker.
    bytes[FIXED_LEDGER.len()] = b'!';
    fs::write(&path, bytes).unwrap();
    let edited = scratch.run(&["ls"]);
    edited.expect(1);
    assert!(edited.stderr.contains("line 4"));
}

#[test]
fn whole_event_with_extra_bytes_is_fatal() {
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    let mut lines = FIXED_LEDGER.lines();
    let first = lines.next().unwrap().as_bytes();
    let second = lines.next().unwrap().as_bytes();
    for extra in [second, b" {", b"junk", b"\xff"] {
        let bytes = [b"\n  ".as_slice(), first, extra].concat();
        fs::write(&path, &bytes).unwrap();
        let read = scratch.run(&["ls"]);
        let write = scratch.run(DECLARE);
        assert_eq!((read.code, write.code), (1, 1));
        for run in [read, write] {
            assert!(
                run.stderr.contains("line 2 is not a valid pinki event"),
                "{}",
                run.stderr
            );
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn terminated_damage_is_fatal() {
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    for bad in [b"{oops\n".as_slice(), b"\xff\n", b"{}\n"] {
        for suffix in ["", FIXED_LEDGER] {
            let bytes = [FIXED_LEDGER.as_bytes(), bad, suffix.as_bytes()].concat();
            fs::write(&path, &bytes).unwrap();
            for args in [&["ls"][..], DECLARE] {
                let run = scratch.run(args);
                run.expect(1);
                assert!(run.stderr.contains("line 4"), "{}", run.stderr);
                assert!(!run.stderr.contains("torn"));
                assert_eq!(fs::read(&path).unwrap(), bytes);
            }
        }
    }
}

fn history(rows: usize) -> String {
    let line = FIXED_LEDGER.lines().next().unwrap();
    (0..rows)
        .map(|i| format!("{}\n", line.replace("\"a\"", &format!("\"seed{i}\""))))
        .collect()
}

#[test]
fn twenty_distinct_writers() {
    let scratch = Scratch::new();
    scratch.touch();
    fs::write(scratch.ledger(), history(18_000)).unwrap();
    let barrier = std::sync::Barrier::new(20);
    let start = std::time::Instant::now();
    let runs = std::thread::scope(|scope| {
        let writers: Vec<_> = (0..20)
            .map(|i| {
                let id = format!("writer{i}");
                let (scratch, barrier) = (&scratch, &barrier);
                scope.spawn(move || {
                    let mut args = DECLARE.to_vec();
                    args[3] = &id;
                    barrier.wait();
                    scratch.run(&args)
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    eprintln!(
        "20 writers in {:?}, {} succeeded",
        start.elapsed(),
        runs.iter().filter(|r| r.code == 0).count()
    );
    let lines = scratch.lines();
    for (i, run) in runs.iter().enumerate() {
        run.expect(0);
        assert_eq!(run.id(), format!("writer{i}"));
        assert!(lines[18_000..]
            .iter()
            .any(|line| line.contains(&format!("\"id\":\"writer{i}\""))));
    }
    assert_eq!(lines.len(), 18_020);
}

#[test]
fn one_writer_per_id() {
    // Give even a fast process real history to fold after its read.
    let seed = history(128);
    let mut failures = Vec::new();
    for round in 0..20 {
        let scratch = Scratch::new();
        scratch.touch();
        fs::write(scratch.ledger(), &seed).unwrap();
        let runs = race(&scratch, DECLARE);
        let wins = runs.iter().filter(|r| r.code == 0).count();
        let events = scratch.events();
        let count = events.iter().filter(|e| e["id"] == "shared").count();
        if (wins, count, events.len()) != (1, 1, 129) {
            failures.push((round, wins, count));
        }
        let refusal = scratch.run(DECLARE);
        refusal.expect(1);
        assert!(refusal.stderr.contains("already declared"));
        for loser in runs.iter().filter(|r| r.code != 0) {
            loser.expect(1);
            assert_eq!(loser.stderr, refusal.stderr);
        }
    }
    assert!(
        failures.is_empty(),
        "{}/20 failed (round, wins, events): {failures:?}",
        failures.len()
    );
}

fn race(scratch: &Scratch, args: &[&str]) -> Vec<Run> {
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let writers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    scratch.run(args)
                })
            })
            .collect();
        writers.into_iter().map(|w| w.join().unwrap()).collect()
    })
}

#[test]
fn resolve_and_assess_once() {
    let scratch = Scratch::new();
    scratch.run(DECLARE).expect(0);
    for args in [
        &["resolve", "shared", "--released"][..],
        &[
            "assess",
            "shared",
            "--violated",
            "--observer",
            "peer",
            "--ts",
            PAST,
        ],
    ] {
        let runs = race(&scratch, args);
        let refusal = scratch.run(args);
        refusal.expect(1);
        assert_eq!(runs.iter().filter(|r| r.code == 0).count(), 1);
        for loser in runs.iter().filter(|r| r.code != 0) {
            loser.expect(1);
            assert_eq!(loser.stderr, refusal.stderr);
        }
    }
    assert_eq!(scratch.events().len(), 3);
}

#[cfg(target_os = "linux")]
#[test]
fn waiting_writer_follows_path() {
    for replace in [true, false] {
        let scratch = Scratch::new();
        scratch.touch();
        let path = scratch.ledger();
        fs::write(&path, FIXED_LEDGER).unwrap();
        let holder = fs::File::open(&path).unwrap();
        holder.try_lock().unwrap();
        let child = Command::new(BIN)
            .env("PINKI_LEDGER", &path)
            .args(DECLARE)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Wait for the open, without guessing how long startup takes.
        let fds = format!("/proc/{}/fd", child.id());
        let start = std::time::Instant::now();
        while !fs::read_dir(&fds)
            .unwrap()
            .any(|entry| fs::read_link(entry.unwrap().path()).as_ref().ok() == Some(&path))
        {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let other = scratch.dir.join("other");
        if replace {
            fs::copy(&path, &other).unwrap();
            fs::rename(other, &path).unwrap();
        } else {
            fs::rename(&path, other).unwrap();
        }
        drop(holder);
        assert!(child.wait_with_output().unwrap().status.success());
        let events = scratch.events();
        assert_eq!(events.len(), if replace { 4 } else { 1 });
        assert_eq!(events.last().unwrap()["id"], "shared");
    }
}

#[cfg(target_os = "linux")]
fn expect_pipe_refusal(path: &Path, stdin: Stdio) {
    let mut child = Command::new(BIN)
        .env("PINKI_LEDGER", path)
        .args(DECLARE)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() >= 5 {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("writer did not refuse {} within 5 seconds", path.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{err}");
    assert!(err.contains("cannot use a pipe as a ledger"), "{err}");
    assert!(output.stdout.is_empty());
}

#[cfg(target_os = "linux")]
fn stdin_pipe(bytes: &[u8]) -> Stdio {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(bytes).unwrap();
    Stdio::from(reader)
}

#[cfg(target_os = "linux")]
#[test]
fn writer_refuses_empty_stdin_pipe() {
    expect_pipe_refusal(Path::new("/dev/stdin"), stdin_pipe(b""));
}

#[cfg(target_os = "linux")]
#[test]
fn writer_refuses_populated_stdin_pipe() {
    let scratch = Scratch::new();
    scratch.run(DECLARE).expect(0);
    let ledger = fs::read(scratch.ledger()).unwrap();
    let listed = Command::new(BIN)
        .env("PINKI_LEDGER", "/dev/stdin")
        .arg("ls")
        .stdin(stdin_pipe(&ledger))
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    assert!(String::from_utf8(listed.stdout).unwrap().contains("shared"));
    expect_pipe_refusal(Path::new("/dev/stdin"), stdin_pipe(&ledger));
}

#[cfg(target_os = "linux")]
#[test]
fn writer_refuses_held_open_fifo() {
    let scratch = Scratch::new();
    let fifo = scratch.dir.join("fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    // Linux lets the test process open both ends without a peer.
    let _holder = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    expect_pipe_refusal(&fifo, Stdio::null());
}

#[test]
fn warnings_follow_unlock() {
    use std::io::Read;
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    // More than a pipe can hold. Stop draining just after the first byte.
    let unknown = "{\"ts\":\"2020-01-01T00:00:00Z\",\"type\":\"future\"}\n";
    fs::write(&path, unknown.repeat(10_000) + "{").unwrap();
    let mut child = Command::new(BIN)
        .env("PINKI_LEDGER", &path)
        .args(DECLARE)
        .args(["--on", "missing"])
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0];
    child
        .stderr
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    let file = fs::File::open(&path).unwrap();
    let lock = file.try_lock();
    drop(file);
    let output = child.wait_with_output().unwrap();
    lock.expect("writer still held the lock at the first warning");
    assert!(output.status.success());
    let warnings = String::from_utf8([first.as_slice(), &output.stderr].concat()).unwrap();
    let lines: Vec<_> = warnings.lines().collect();
    assert_eq!(lines.len(), 10_002);
    assert!(lines[0].contains("line 1: unknown event type"));
    assert!(lines[9_999].contains("line 10000: unknown event type"));
    assert!(lines[10_000].contains("line 10001: torn write"));
    assert!(lines[10_001].contains("declares `missing`"));
    assert_eq!(output.stdout, b"shared\tconditional\n");
}

#[test]
fn writer_death_releases_lock() {
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    let file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.try_lock().unwrap();
    // The child inherits the locked descriptor and waits for input.
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(file)
        .spawn()
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    scratch.run(DECLARE).expect(0);
}

#[test]
fn reader_skips_writer_lock() {
    let scratch = Scratch::new();
    let run = scratch.run(&["ls"]);
    run.expect(1);
    assert!(!scratch.ledger().exists());
    scratch.run(DECLARE).expect(0);
    let file = fs::OpenOptions::new()
        .append(true)
        .open(scratch.ledger())
        .unwrap();
    file.try_lock().unwrap();
    let start = std::time::Instant::now();
    scratch.run(&["show", "shared"]).expect(0);
    assert!(start.elapsed().as_secs() < 1);
}

#[test]
fn whole_event_without_lf() {
    let scratch = Scratch::new();
    scratch.touch();
    let path = scratch.ledger();
    fs::write(&path, FIXED_LEDGER.trim_end()).unwrap();
    let run = scratch.run(DECLARE);
    run.expect(0);
    assert!(run.stderr.is_empty());
    let expected = concat!(
        r#"{"ts":"2020-01-01T00:00:00Z","source":"supplied","type":"promise","id":"shared","promise":"café","by":"debtor","to":"creditor","until":"2099-01-01T00:00:00Z"}"#,
        "\n",
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        format!("{FIXED_LEDGER}{expected}")
    );
    scratch.run(&["show", "a"]).expect(0);
}

#[test]
fn invalid_declaration_creates_nothing() {
    let scratch = Scratch::new();
    for extra in [["--ts", FUTURE], ["--task", " "], ["--on", " "]] {
        let mut args = DECLARE[..DECLARE.len() - 2].to_vec();
        args.extend(extra);
        scratch.run(&args).expect(2);
        assert!(!scratch.ledger().exists(), "{extra:?}");
    }
}

#[test]
fn every_verb_skips_damage() {
    let normal = Scratch::new();
    let damaged = Scratch::new();
    normal.touch();
    damaged.touch();
    let path = damaged.ledger();
    let mut line = 1;
    for args in [
        DECLARE,
        &["amend", "shared", "--until", FUTURE, "--ts", PAST],
        &["resolve", "shared", "--released", "--ts", PAST],
        &[
            "correct",
            "shared",
            "--as",
            "cancelled",
            "--by",
            "creditor",
            "--reason",
            "mistake",
            "--ts",
            PAST,
        ],
        &[
            "assess",
            "shared",
            "--violated",
            "--observer",
            "peer",
            "--ts",
            PAST,
        ],
    ] {
        // Valid JSON without an event is still unreadable.
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{}")
            .unwrap();
        let write = damaged.run(args);
        expect_torn(&write, &path, line);
        assert_eq!(write.stdout, normal.run(args).expect(0).stdout);
        line += 2;
    }
    for args in [
        &["show", "shared", "--json"][..],
        &["export", "--now", FIXED_NOW],
        &["ls", "--all", "--json"],
        &["a2a", "task", "--ext", "v0", "--now", FIXED_NOW, "shared"],
        &[
            "a2a", "task", "--node", "example", "--seat", "reader", "--now", FIXED_NOW, "shared",
        ],
    ] {
        let read = damaged.run(args);
        assert_eq!(read.expect(0).stdout, normal.run(args).expect(0).stdout);
        for n in (1..line).step_by(2) {
            expect_torn(&read, &path, n);
        }
    }
}

mod open_list {
    use super::*;

    fn sample() -> (Scratch, PathBuf) {
        let s = Scratch::new();
        let copy = s.ledger().with_added_extension("open");
        s.run(DECLARE).expect(0);
        s.run(&["resolve", "shared", "--released"]).expect(0);
        s.promise("live", "a", "b", FUTURE);
        let bytes = fs::read(&copy).expect("writer built the open copy");
        assert!(!bytes.windows(6).any(|w| w == b"shared"));
        (s, copy)
    }

    fn compare(s: &Scratch, copy: &Path, args: &[&str]) -> Run {
        let cached = s.run(args);
        let hidden = s.dir.join("hidden");
        fs::rename(copy, &hidden).unwrap();
        let full = s.run(args);
        assert!(!copy.exists(), "reader created the copy");
        fs::rename(hidden, copy).unwrap();
        assert_eq!(cached.code, full.code, "{args:?}");
        assert_eq!(cached.stdout, full.stdout, "{args:?}");
        assert_eq!(cached.stderr, full.stderr, "{args:?}");
        cached
    }

    const MAGIC: &[u8] = b"pinki-open\0";

    fn check_collision(name: &str, keeps_short_header: bool) {
        let s = Scratch::new();
        let path = s.dir.join(name);
        let write = || {
            s.run_with_bare_ledger("work", DECLARE).expect(0);
            let list = s.run_with_bare_ledger("work", &["ls"]);
            assert!(list.expect(0).stdout.contains("shared"));
            fs::remove_file(s.dir.join("work")).unwrap();
        };

        s.run_with_bare_ledger(name, DECLARE).expect(0);
        let ledger = fs::read(&path).unwrap();
        assert!(ledger.starts_with(b"{"));
        let preserve = |bytes: &[u8]| {
            fs::write(&path, bytes).unwrap();
            write();
            assert!(fs::read(&path).unwrap() == bytes, "{name} was replaced");
        };
        for bytes in [&ledger[..], b"notes", b"\x01other", b"pinki-opex"] {
            preserve(bytes);
        }
        if keeps_short_header {
            for len in 0..=MAGIC.len() {
                preserve(&MAGIC[..len]);
            }
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), b"text").unwrap();
        write();
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"text");
        #[cfg(unix)]
        {
            let target = s.dir.join("target");
            fs::rename(&path, s.dir.join("folder")).unwrap();
            fs::write(&target, b"text").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            write();
            assert_eq!(fs::read_link(&path).unwrap(), target);
            assert_eq!(fs::read(target).unwrap(), b"text");
        }
    }

    #[test]
    fn preserve_foreign_copy() {
        check_collision("work.open", true);
    }

    #[test]
    fn recover_interrupted_refresh() {
        let (s, copy) = sample();
        let tmp = copy.with_added_extension("tmp");
        let original = fs::read(&copy).unwrap();
        for len in 0..=MAGIC.len() + 1 {
            fs::write(&tmp, &original[..len]).unwrap();
            assert_eq!(fs::read(&tmp).unwrap(), original[..len]);
            let id = s.promise("after interruption", "a", "b", FUTURE);
            assert!(
                !tmp.try_exists().unwrap(),
                "{len}-byte leftover still present"
            );
            let fresh = fs::read(&copy).unwrap();
            assert!(
                fresh.windows(id.len()).any(|w| w == id.as_bytes()),
                "copy stayed stale after a {len}-byte leftover"
            );
        }
    }

    #[test]
    fn preserve_foreign_temporary_file() {
        check_collision("work.open.tmp", false);
        let (s, copy) = sample();
        let tmp = copy.with_added_extension("tmp");
        let original = fs::read(&copy).unwrap();
        fs::write(&tmp, b"notes").unwrap();
        s.promise("still appended", "a", "b", FUTURE);
        assert_eq!(fs::read(tmp).unwrap(), b"notes");
        assert!(
            fs::read(copy).unwrap() == original,
            "temporary name bypassed"
        );
        assert!(s.run(&["ls"]).expect(0).stdout.contains("still appended"));
    }

    #[test]
    fn replace_other_copy_versions() {
        let (s, copy) = sample();
        let mut data = fs::read(&copy).unwrap();
        assert!(data.starts_with(MAGIC));
        let version = data[MAGIC.len()];
        for other in [version - 1, version + 1] {
            data[MAGIC.len()] = other;
            fs::write(&copy, &data).unwrap();
            let id = s.promise("refresh", "a", "b", FUTURE);
            let fresh = fs::read(&copy).unwrap();
            assert_eq!(fresh[MAGIC.len()], version);
            assert!(fresh.windows(id.len()).any(|w| w == id.as_bytes()));
        }
    }

    #[test]
    fn scopes_and_warnings() {
        let (s, copy) = sample();
        fs::OpenOptions::new()
            .append(true)
            .open(s.ledger())
            .unwrap()
            .write_all(b"\n{\"ts\":\"?\",\"type\":\"future\"}\n{")
            .unwrap();
        s.promise("last", "a", "c", PAST);
        for args in [
            &["ls"][..],
            &["ls", "--open", "--json"],
            &["ls", "--all"],
            &["ls", "--overdue"],
            &["ls", "--by", "nobody"],
            &["ls", "--tree", "--to", "c"],
            &["ls", "--tree", "--json"],
            &["ls", "--state", "released"],
            &["ls", "--state", "detached"],
            &["ls", "--state", "conditional", "--tree"],
        ] {
            let r = compare(&s, &copy, args);
            expect_torn(&r, &s.ledger(), 6);
            assert!(r.stderr.contains("line 5: unknown event"));
        }
        fs::OpenOptions::new()
            .append(true)
            .open(s.ledger())
            .unwrap()
            .write_all(b"{")
            .unwrap();
        expect_torn(&compare(&s, &copy, &["ls"]), &s.ledger(), 8);
    }

    #[test]
    fn external_changes() {
        let (s, copy) = sample();
        use std::io::{Seek, SeekFrom};
        s.promise("last", "a", "b", FUTURE);
        let path = s.ledger();
        let old = fs::read_to_string(&path).unwrap();
        let first = old.lines().next().unwrap();
        let fresh = first.replace("shared", "joined");
        let changed = old.replace("live", "edit");
        assert_eq!(changed.len(), old.len());
        let time = path.metadata().unwrap().modified().unwrap();
        let mut file = fs::File::options().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(old.find("live").unwrap() as u64))
            .unwrap();
        file.write_all(b"edit").unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), time);
        let ls = &["ls", "--json"];
        assert!(compare(&s, &copy, ls).stdout.contains("edit"));
        fs::write(&path, &old).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(fresh.as_bytes())
            .unwrap();
        assert!(compare(&s, &copy, ls).stdout.contains("joined"));
        fs::write(&path, format!("{fresh}\n{old}")).unwrap();
        assert!(compare(&s, &copy, ls).stdout.contains("joined"));
        fs::write(&path, first).unwrap();
        assert!(compare(&s, &copy, ls).stdout.contains("shared"));
        let replacement = s.dir.join("replacement");
        fs::write(&replacement, changed).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert!(compare(&s, &copy, ls).stdout.contains("edit"));
        fs::write(path, format!("{first}\n!\n{old}")).unwrap();
        compare(&s, &copy, ls).expect(1);
    }

    #[test]
    fn disposable() {
        let (s, copy) = sample();
        let ls = &["ls"];
        let good = fs::read(&copy).unwrap();
        let mut damaged = good.clone();
        // A valid JSON event can still be damaged.
        let start = good.windows(4).position(|w| w == b"live").unwrap();
        damaged[start..start + 4].copy_from_slice(b"edit");
        let mut newer = good.clone();
        newer[MAGIC.len()] += 1;
        for bytes in [vec![], good[..10].to_vec(), damaged, newer] {
            fs::write(&copy, &bytes).unwrap();
            assert!(compare(&s, &copy, ls).stdout.contains("live"));
            assert_eq!(fs::read(&copy).unwrap(), bytes);
        }
        fs::remove_file(&copy).unwrap();
        s.promise("rebuilt", "a", "b", FUTURE);
        assert!(compare(&s, &copy, ls).stdout.contains("rebuilt"));
        fs::remove_file(&copy).unwrap();
        fs::create_dir(&copy).unwrap();
        s.promise("still works", "a", "b", FUTURE);
        assert!(compare(&s, &copy, ls).stdout.contains("still works"));
        assert_eq!(fs::read_dir(copy.parent().unwrap()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn ledger_must_survive_a_copy_name_collision() {
        let s = Scratch::new();
        s.touch();
        let target = s.ledger().with_added_extension("open");
        fs::rename(s.ledger(), &target).unwrap();
        std::os::unix::fs::symlink(&target, s.ledger()).unwrap();
        s.run(DECLARE).expect(0);
        assert_eq!(s.events()[0]["id"], "shared");
        assert!(s.run(&["ls"]).expect(0).stdout.contains("shared"));
    }

    #[cfg(unix)]
    #[test]
    fn permissions_and_rename() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (s, copy) = sample();
        let held = fs::File::open(&copy).unwrap();
        s.promise("next", "a", "b", FUTURE);
        assert_ne!(
            held.metadata().unwrap().ino(),
            copy.metadata().unwrap().ino()
        );
        assert_eq!(copy.metadata().unwrap().mode() & 0o077, 0);
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(compare(&s, &copy, &["ls"]).stdout.contains("next"));
        let parent = copy.parent().unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o555)).unwrap();
        let write = s.run(&[
            "resolve",
            s.events()[2]["id"].as_str().unwrap(),
            "--released",
        ]);
        let read = s.run(&["ls"]);
        fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
        write.expect(0);
        assert!(!read.expect(0).stdout.contains("live"));
    }

    #[test]
    fn full_history() {
        let (s, copy) = sample();
        compare(&s, &copy, &["show", "shared"]).expect(0);
        compare(&s, &copy, &["show", "absent"]).expect(1);
        assert!(s.run(DECLARE).expect(1).stderr.contains("already declared"));
        for args in [
            &["amend", "shared", "--until", PAST][..],
            &["resolve", "shared", "--released"],
        ] {
            assert!(s.run(args).expect(1).stderr.contains("already resolved"));
        }
        fs::rename(s.ledger(), s.dir.join("saved")).unwrap();
        for args in [&["show", "shared"][..], &["show", "absent"], &["ls"]] {
            assert!(s.run(args).expect(1).stderr.contains("does not exist"));
        }
        fs::create_dir(s.ledger()).unwrap();
        assert!(s
            .run(&["show", "absent"])
            .expect(1)
            .stderr
            .contains("ledger "));
    }
}
