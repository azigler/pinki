//! The nine verbs — DESIGN.md §5.
//!
//! Writers lock the ledger before reading and folding it. They release the lock
//! on refusal or after appending and refreshing the disposable open list.
//! Readers take no lock. The ledger alone holds the state.
//!
//! ## Where validation lives
//!
//! The strictness DESIGN.md asks for is enforced *here*, at the edge where input
//! arrives, and deliberately not in [`crate::state`]'s fold — which must be able to
//! read a ledger somebody else wrote, including one that breaks these rules. So:
//! `--evidence` must be present and non-blank for `--satisfied` (§4), `--until` must
//! parse as an instant, and a stdin record may not carry a field pinki does not know.
//! `meta` — §1's one open door — is checked here too, and only here: it must be an
//! object, it may not be empty, and it is capped at [`MAX_META_BYTES`]. What is
//! *inside* it is never inspected, by this module or any other.
//!
//! ## Exit codes
//!
//! See [`Fail`]. `2` is malformed input, `1` is an operational failure, `0` is
//! success — and every error message goes to stderr, never stdout, so a `--json`
//! pipeline never receives prose.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, IsTerminal, Read, Write};
use std::net::IpAddr;
use std::process::Command as ProcessCommand;
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::a2a;
use crate::cli::{
    A2aCommand, A2aExt, AmendArgs, AssessArgs, Command, CorrectArgs, LsArgs, PromiseArgs,
    ResolveArgs, Scope, ShowArgs,
};
use crate::event::{CorrectAs, Event, EventBody, Resolution, RETRACTED, VIOLATED};
use crate::export;
use crate::id;
use crate::ledger;
use crate::record::{canonical_within, Meta, Promise};
use crate::state::{fold, Fold, GraphVisit, Horizon, PromiseView, State};

/// A command that did not succeed.
///
/// Two kinds, because they mean different things to whoever is reading:
///
/// - [`Fail::Usage`] — the command as typed is malformed. Exit **2**, which is also
///   what clap's own parse errors exit with, so a caller sees one code for "you asked
///   for something that isn't a command."
/// - [`Fail::Op`] — the command was well formed and could not be carried out: an id
///   nothing declares, a promise already resolved, a ledger that will not read or that
///   a read-only verb cannot find. Exit **1**.
///
/// Success is **0**. Errors are printed to stderr by `main`.
#[derive(Debug)]
pub enum Fail {
    /// Malformed input or a usage error. Exit code 2.
    Usage(String),
    /// The command was well formed but could not be carried out. Exit code 1.
    Op(String),
}

impl Fail {
    /// The process exit code for this failure.
    pub fn code(&self) -> i32 {
        match self {
            Fail::Usage(_) => 2,
            Fail::Op(_) => 1,
        }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Usage(message) | Fail::Op(message) => f.write_str(message),
        }
    }
}

/// Dispatch one parsed command.
pub fn run(command: Command) -> Result<(), Fail> {
    match command {
        Command::Promise(args) => promise(args),
        Command::Amend(args) => amend(args),
        Command::Resolve(args) => resolve(args),
        Command::Correct(args) => correct(args),
        Command::Assess(args) => assess(args),
        Command::Ls(args) => ls(args),
        Command::Show(args) => show(args),
        Command::Export(args) => export::run(args),
        Command::A2a { command } => match command {
            A2aCommand::Card { ext } => a2a_card(ext),
            A2aCommand::Task {
                ids,
                node,
                seat,
                ext,
                now,
            } => a2a_task(&ids, node.as_deref(), seat.as_deref(), ext, now.as_deref()),
        },
    }
}

// ---------------------------------------------------------------- promise

/// A promise as it arrives from stdin — §5: "`pinki promise` reads JSON on stdin like
/// everything else."
///
/// A local mirror of [`Promise`] rather than the record itself, for two reasons:
/// `id` is optional on the way in (pinki mints one), and `deny_unknown_fields` is a
/// property of *input*, not of the record. A record deserialized without it would
/// drop a typo'd key silently — `"untl"` becoming a missing deadline — which is
/// precisely the failure this tool exists to catch.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Incoming {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ts: Option<String>,
    promise: String,
    by: String,
    to: String,
    #[serde(default)]
    on: Option<String>,
    until: String,
    #[serde(default)]
    within: Option<String>,
    #[serde(default)]
    task: Option<String>,
    /// Taken as an untyped value rather than a [`Meta`] so that "meta is not an
    /// object" is refused in pinki's own words, citing §1, exactly as the `--meta`
    /// flag's is — instead of in serde's, which would say `invalid type` and cite
    /// nothing.
    #[serde(default)]
    meta: Option<serde_json::Value>,
}

fn promise(args: PromiseArgs) -> Result<(), Fail> {
    let incoming = match args.text {
        // Flag mode. Chosen by the presence of TEXT, so stdin is never read here and
        // a command that looks complete on the line behaves as it looks.
        Some(text) => Incoming {
            id: args.id,
            ts: args.ts,
            promise: text,
            by: required_flag(args.by, "--by")?,
            to: required_flag(args.to, "--to")?,
            on: args.on,
            until: required_flag(args.until, "--until")?,
            within: args.within,
            task: args.task,
            meta: match &args.meta {
                Some(json) => Some(parse_meta(json)?),
                None => None,
            },
        },
        None => {
            // The other flags are ignored on this path, which is a wart this change
            // does not inherit: dropping provenance silently at the seam is the exact
            // defect §1's open door exists to close, so `--meta` says so instead.
            if args.meta.is_some() {
                return Err(Fail::Usage(
                    "--meta and a record on stdin are two ways to say the same thing, and pinki \
                     will not guess which one you meant: put `meta` inside the record you are \
                     piping in (§1). Nothing was appended"
                        .into(),
                ));
            }
            if args.within.is_some() {
                return Err(Fail::Usage(
                    "--within and a record on stdin are two ways to say the same thing, and \
                     pinki will not guess which one you meant: put `within` inside the record \
                     you are piping in (§1). Nothing was appended"
                        .into(),
                ));
            }
            let mut incoming = read_incoming_from_stdin()?;
            if let Some(ts) = args.ts {
                if incoming.ts.is_some() {
                    return Err(Fail::Usage(
                        "--ts and `ts` in the stdin record both supply the event timestamp; \
                         choose one. Nothing was appended"
                            .into(),
                    ));
                }
                incoming.ts = Some(ts);
            }
            incoming
        }
    };

    let text = non_blank(&incoming.promise, "the promise text")?;
    let by = non_blank(&incoming.by, "`by`")?;
    let to = non_blank(&incoming.to, "`to`")?;
    let until = parse_until(&incoming.until)?;
    // `within` is checked before the ledger is consulted, like `--until`: a horizon
    // pinki cannot read is malformed whether or not the antecedent exists. It means
    // "after `on` is satisfied", so without `on` it has nothing to run from.
    let within = match &incoming.within {
        Some(raw) => {
            if incoming.on.is_none() {
                return Err(Fail::Usage(
                    "--within runs from the moment the antecedent is satisfied, so it needs \
                     --on ID (§1). Nothing was appended"
                        .into(),
                ));
            }
            Some(parse_within(raw)?)
        }
        None => None,
    };
    let meta = match &incoming.meta {
        Some(value) => Some(check_meta(value)?),
        None => None,
    };

    // §1's id policy, checked before the ledger is consulted for the same reason
    // `--until` is: an id pinki will not accept is malformed whether or not the ledger
    // happens to hold it. A supplied id is *opaque* — any non-blank string with no
    // whitespace, no control characters and no invisible ones, bounded, and not
    // squatting the minted `pnk_` namespace — because an adopter's existing ids are
    // already referenced from elsewhere, and §7's join needs both parties' keys, not
    // pinki-minted ones.
    let supplied = match incoming.id {
        Some(given) => {
            let given = given.trim().to_string();
            id::check_supplied(&given)
                .map_err(|e| Fail::Usage(format!("`{given}` will not do as an id: {e}")))?;
            Some(given)
        }
        None => None,
    };

    // Validate before creating a ledger, but stamp a new event only after
    // acquiring the lock.
    let task = incoming
        .task
        .as_deref()
        .map(|s| non_blank(s, "`task`"))
        .transpose()?;
    let on = incoming
        .on
        .as_deref()
        .map(|s| non_blank(s, "`on`"))
        .transpose()?;
    let supplied_ts = supplied_timestamp(incoming.ts.as_deref())?;
    let (mut writer, events) = ledger::Writer::open(&ledger::path(), true)?;
    let now = now_to_the_second();
    let (event_ts, source) = supplied_ts.unwrap_or_else(|| (now.to_string(), "cli"));

    // Only declarations reserve a supplied id or establish an antecedent.
    // Neither check needs to compute every promise's current state.
    let declared = |id: &str| {
        events
            .iter()
            .any(|e| matches!(&e.body, EventBody::Promise(p) if p.id == id))
    };
    let id = match supplied {
        // Being permissive about the *shape* is safe because uniqueness is not
        // negotiable: this is §4's first-declaration-wins guard, and it does not care
        // which space the id came from. A supplied id that collides with one pinki
        // minted earlier is refused by exactly this line.
        Some(given) => {
            if declared(&given) {
                return Err(Fail::Op(format!(
                    "`{given}` is already declared in {} — ids are stable, so pinki will not \
                     redeclare one (§4: the first declaration wins)",
                    ledger::path().display()
                )));
            }
            given
        }
        // Ask the ledger which ids are spoken for rather than trusting the size of
        // the id space. `subject()` covers ids named by a dangling resolve or assess
        // too, which a joined ledger routinely carries.
        None => {
            let taken: HashSet<String> = events.iter().map(|e| e.subject().to_string()).collect();
            id::mint(&taken).map_err(|e| Fail::Op(e.to_string()))?
        }
    };

    if let Some(antecedent) = &on {
        // §3's table and the fold both read an unknown antecedent as
        // `conditional` — "an id this ledger has never heard of has certainly not
        // satisfied" — so this is a warning, not a refusal. Ledgers get joined,
        // and half a conversation is a normal thing to hold.
        if !declared(antecedent) {
            writer.warn(format_args!(
                "pinki: warning: nothing in {} declares `{antecedent}`; recording the \
                     promise as conditional on it anyway",
                ledger::path().display()
            ));
        }
    }

    let record = Promise {
        id: id.clone(),
        promise: text,
        by,
        to,
        on,
        until,
        within,
        task,
        // Attached below, the one way every event type gets it.
        meta: None,
    };

    let event =
        Event::new(event_ts, EventBody::promise(record).with_meta(meta)).with_source(source);
    let state = writer.append(events, event, now)?;

    report(state, &id);
    Ok(())
}

/// Read one record as JSON from stdin.
///
/// A terminal on stdin means nothing was piped in — the user typed `pinki promise`
/// with no text and no input, and blocking on a tty they did not ask to fill would
/// look like a hang.
fn read_incoming_from_stdin() -> Result<Incoming, Fail> {
    const FORMS: &str = "give the promise text as an argument \
         (pinki promise TEXT --by WHO --to WHO --until ISO), or pipe one record as JSON on stdin";

    if io::stdin().is_terminal() {
        return Err(Fail::Usage(format!("no promise given: {FORMS}")));
    }

    let mut text = String::new();
    io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Fail::Usage(format!("could not read the record from stdin: {e}")))?;

    if text.trim().is_empty() {
        return Err(Fail::Usage(format!("nothing on stdin: {FORMS}")));
    }

    serde_json::from_str(&text).map_err(|e| {
        Fail::Usage(format!(
            "the record on stdin is not a promise: {e}\n\
             expected an object with `promise`, `by`, `to`, `until`, and optionally `id`, `on`, \
             `within`, `task`, `meta`, `ts` — no other keys"
        ))
    })
}

// ---------------------------------------------------------------- amend

fn is_before(before: &str, after: &str) -> bool {
    Timestamp::from_str(before)
        .ok()
        .zip(Timestamp::from_str(after).ok())
        .is_some_and(|(before, after)| before < after)
}

/// Move a promise's horizon — §4's `amend` event, which is §8.2's answer to "moving a
/// deadline".
///
/// Nothing is rewritten: the `promise` event stays exactly as it was spoken and the
/// amend is appended beside it, so the deadline history is auditable rather than
/// replaced. Two refusals, and both are rules about this ledger rather than about the
/// command as typed, so both are operational failures:
///
/// - **A resolved promise cannot be amended.** It ended; there is no horizon left to
///   move. Same shape as the second-resolve refusal, and the same §4 reason.
/// - **Only the debtor may amend** (§8.2). A promise is the debtor's own declaration
///   and moving its horizon is a new act by the same party. This is a check on the
///   *speech act*, not an authority claim — pinki authenticates nobody (§4: "it records
///   who claimed what") — so it lives here at the edge and the fold still reads an
///   amend written by anyone.
fn amend(args: AmendArgs) -> Result<(), Fail> {
    // The shape of the command is checked before the ledger is consulted: an unreadable
    // deadline is malformed whether or not the id exists.
    let until = parse_until(&args.until)?;
    let ask_at = match std::env::var("PINKI_AMEND_ASK_AT") {
        Ok(value) if value.is_empty() => 3,
        Ok(value) => {
            let invalid = || {
                Fail::Usage(
                    "PINKI_AMEND_ASK_AT must contain only ASCII digits fitting u64 (0 disables it)"
                        .into(),
                )
            };
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(invalid());
            }
            value.parse::<u64>().map_err(|_| invalid())?
        }
        Err(std::env::VarError::NotPresent) => 3,
        Err(err) => {
            return Err(Fail::Usage(format!(
                "PINKI_AMEND_ASK_AT is not valid text: {err}"
            )))
        }
    };
    let reason = match &args.reason {
        Some(reason) => Some(non_blank(reason, "--reason")?),
        None => None,
    };
    let meta = meta_flag(args.meta.as_deref())?;

    let supplied_by = args
        .by
        .as_deref()
        .map(|by| non_blank(by, "`by`"))
        .transpose()?;
    let supplied_ts = supplied_timestamp(args.ts.as_deref())?;
    let (writer, events) = read_ledger(&args.id, "amend")?;
    let now = now_to_the_second();
    let (event_ts, source) = supplied_ts.unwrap_or_else(|| (now.to_string(), "cli"));

    let (by, binding_limit, move_number) = {
        let folded = fold(&events, now);
        let view = folded
            .get(&args.id)
            .ok_or_else(|| unknown_id(&args.id, "amend"))?;

        if let Some(event) = view.resolution {
            let kind = event
                .resolution()
                .map(Resolution::as_str)
                .unwrap_or("resolved");
            return Err(Fail::Op(format!(
                "`{}` is already resolved: {kind} at {}. A resolve ends the promise and the first \
                 one wins (§4), so there is no horizon left to move — nothing was appended",
                args.id, event.ts
            )));
        }

        let debtor = view.record.by.clone();
        let by = match supplied_by {
            Some(given) => {
                if given != debtor {
                    return Err(Fail::Op(format!(
                        "`{given}` may not amend `{}`: moving a horizon is the debtor's own act, \
                         and the debtor here is `{debtor}` (§8.2). An observer who thinks this \
                         deadline should move is making an assessment, not a new promise — \
                         `pinki assess {} --violated --observer {given}` publishes that, \
                         attributed. Nothing was appended",
                        args.id, args.id
                    )));
                }
                given
            }
            None => debtor,
        };
        let move_number =
            (!args.automated && ask_at > 0 && is_before(view.until(), &until)).then(|| {
                1 + view
                    .horizons
                    .windows(2)
                    .filter(|pair| is_before(pair[0].until, pair[1].until))
                    .count()
            });
        // Warn only about a later `until` when the relative limit already bound.
        let binding_limit = view.relative_until.as_ref().filter(|relative| {
            is_before(view.until(), &until)
                && is_before(relative, &until)
                && view
                    .effective_until
                    .as_ref()
                    .is_some_and(|old| !is_before(old, relative))
        });
        (by, binding_limit.cloned(), move_number)
    };

    let missing_reason = reason.is_none();
    let event = Event::new(
        event_ts,
        EventBody::amend(&args.id, by, until, reason).with_meta(meta),
    )
    .with_source(source);
    let state = writer.append(events, event, now)?;

    if let Some(relative) = binding_limit {
        let _ = writeln!(
            io::stderr(),
            "pinki: warning: {}'s horizon is set by its antecedent (t0 + within = {relative}); \
             a later --until does not extend it.",
            args.id
        );
    }

    if let Some(number) = move_number.filter(|&number| number as u64 >= ask_at) {
        let ordinal = [
            "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
            "tenth",
        ];
        let movement = ordinal
            .get(number - 1)
            .map_or_else(|| format!("move {number}"), |name| format!("{name} move"));
        let _ = writeln!(
            io::stderr(),
            "pinki: warning: {movement} of {}: is this still wanted? resolve, release or cancel it if not.",
            args.id
        );
        if missing_reason {
            let _ = writeln!(
                io::stderr(),
                "pinki: warning: a reason is expected from move {ask_at} on (--reason TEXT)."
            );
        }
    }

    report(state, &args.id);
    Ok(())
}

// ---------------------------------------------------------------- resolve

fn resolve(args: ResolveArgs) -> Result<(), Fail> {
    // The shape of the command is checked before the ledger is consulted: a malformed
    // resolve is malformed whether or not the id exists, and nothing should be
    // appended while we still have a question about what was asked for.
    let outcome = resolution_from(&args)?;
    let meta = meta_flag(args.meta.as_deref())?;
    let note = args
        .note
        .as_deref()
        .map(|note| non_blank(note, "--note"))
        .transpose()?;

    let supplied_by = args
        .by
        .as_deref()
        .map(|by| non_blank(by, "`by`"))
        .transpose()?;
    let supplied_ts = supplied_timestamp(args.ts.as_deref())?;
    let (writer, events) = read_ledger(&args.id, "resolve")?;
    let now = now_to_the_second();
    let (event_ts, source) = supplied_ts.unwrap_or_else(|| (now.to_string(), "cli"));

    let default_by = {
        let folded = fold(&events, now);
        let view = folded
            .get(&args.id)
            .ok_or_else(|| unknown_id(&args.id, "resolve"))?;
        let default_by = match outcome {
            // §4's "Issued by" column: the debtor satisfies or cancels, the creditor
            // releases. An explicit --by that disagrees is recorded, never rejected —
            // pinki "records who claimed what".
            Outcome::Satisfied(_) | Outcome::Cancelled(_) | Outcome::Refused(_) => {
                view.record.by.clone()
            }
            Outcome::Released(_) => view.record.to.clone(),
            Outcome::Lapsed(_) => String::new(),
        };
        if let Some(event) = view.resolution {
            let kind = event
                .resolution()
                .map(Resolution::as_str)
                .unwrap_or("resolved");
            return Err(Fail::Op(format!(
                "`{}` is already resolved: {kind} at {}. The first resolve wins (§4), so nothing \
                 was appended — `pinki show {}` for the record",
                args.id, event.ts, args.id
            )));
        }
        if matches!(outcome, Outcome::Lapsed(_)) {
            let until = Timestamp::from_str(view.deadline()).map_err(|e| {
                Fail::Op(format!(
                    "cannot lapse `{}`: current horizon `{}` cannot be evaluated as an instant ({e}). Nothing was appended",
                    args.id,
                    view.deadline()
                ))
            })?;
            if now <= until {
                return Err(Fail::Op(format!(
                    "`{}` may not lapse before its current horizon {} (§4): the clock has not run out. Nothing was appended",
                    args.id, view.deadline()
                )));
            }
        }
        if matches!(outcome, Outcome::Refused(_)) {
            let given = args.by.as_deref().expect("validated --by");
            if given.trim() != view.record.by {
                return Err(Fail::Op(format!(
                    "`{given}` may not refuse `{}`: only debtor `{}` may say the work will not be done (§4). Nothing was appended",
                    args.id, view.record.by
                )));
            }
        }
        default_by
    };

    let by = supplied_by.unwrap_or(default_by);

    let body = match outcome {
        Outcome::Satisfied(evidence) => EventBody::satisfied(&args.id, by, evidence),
        Outcome::Cancelled(reason) => EventBody::cancelled(&args.id, by, reason),
        Outcome::Released(reason) => EventBody::released(&args.id, by, reason),
        Outcome::Lapsed(reason) => EventBody::lapsed(&args.id, by, reason),
        Outcome::Refused(reason) => EventBody::refused(&args.id, by, reason),
    };

    let mut body = body;
    if let EventBody::Resolve { note: slot, .. } = &mut body {
        *slot = note;
    }
    let event = Event::new(event_ts, body.with_meta(meta)).with_source(source);
    let state = writer.append(events, event, now)?;

    report(state, &args.id);
    Ok(())
}

/// The outcomes of §4's resolve table, after validation.
#[derive(Debug)]
enum Outcome {
    Satisfied(Vec<String>),
    Cancelled(String),
    Released(Option<String>),
    Lapsed(Option<String>),
    Refused(String),
}

/// §4's requirements, checked in pinki's own words rather than clap's.
///
/// Evidence is the one rule pinki is strict about: "'done' that points at nothing is
/// the exact failure this whole category of tool exists to catch." Zero references,
/// or one that is blank, is malformed input — exit 2, with nothing appended.
fn resolution_from(args: &ResolveArgs) -> Result<Outcome, Fail> {
    if args.satisfied {
        if args.reason.is_some() {
            return Err(Fail::Usage(
                "--reason is not accepted with --satisfied: satisfaction is claimed with \
                 --evidence, a reference pointing outward at something another party could go \
                 and look at. A prose summary is welcome in a note; it is not evidence (§4)"
                    .into(),
            ));
        }
        if args.evidence.is_empty() {
            return Err(Fail::Usage(
                "--satisfied requires at least one --evidence REF, and pinki will not append a \
                 resolve without one: a resolve event with an empty evidence list is malformed \
                 (§4). A reference is a URL, a file path, a commit SHA, or an A2A \
                 Artifact.artifact_id — pinki never fetches it, it only insists that it points \
                 somewhere"
                    .into(),
            ));
        }
        let mut evidence = Vec::with_capacity(args.evidence.len());
        for reference in &args.evidence {
            let reference = reference.trim();
            if reference.is_empty() {
                return Err(Fail::Usage(
                    "an --evidence value is empty: evidence must point at something another \
                     party could go and look at, so a blank reference is malformed (§4). \
                     Nothing was appended"
                        .into(),
                ));
            }
            evidence.push(reference.to_string());
        }
        return Ok(Outcome::Satisfied(evidence));
    }

    if args.cancelled {
        if !args.evidence.is_empty() {
            return Err(Fail::Usage(
                "--evidence is not accepted with --cancelled: a cancelled promise was not done, \
                 so there is nothing to point at. Say why with --reason (§4)"
                    .into(),
            ));
        }
        let reason = args.reason.as_deref().ok_or_else(|| {
            Fail::Usage(
                "--cancelled requires --reason TEXT: abandoning an obligation without saying why \
                 is the thing pinki exists to make visible (§4)"
                    .into(),
            )
        })?;
        return Ok(Outcome::Cancelled(non_blank(reason, "--reason")?));
    }

    if args.lapsed || args.refused {
        if !args.evidence.is_empty() {
            return Err(Fail::Usage(format!(
                "--evidence is not accepted with --{} (§4): no work was completed. Nothing was appended",
                if args.lapsed { "lapsed" } else { "refused" }
            )));
        }
        if args.by.is_none() {
            return Err(Fail::Usage(format!(
                "--{} requires --by WHO (§4): the terminal claim must name its author. Nothing was appended",
                if args.lapsed { "lapsed" } else { "refused" }
            )));
        }
        if args.refused {
            let reason = args.reason.as_deref().ok_or_else(|| Fail::Usage(
                "--refused requires --reason TEXT (§4): the debtor must say why. Nothing was appended".into()
            ))?;
            return Ok(Outcome::Refused(non_blank(reason, "--reason")?));
        }
        return Ok(Outcome::Lapsed(
            args.reason
                .as_deref()
                .map(|r| non_blank(r, "--reason"))
                .transpose()?,
        ));
    }

    // --released. Clap's ArgGroup makes this the only remaining case.
    if !args.evidence.is_empty() {
        return Err(Fail::Usage(
            "--evidence is not accepted with --released: releasing is the creditor letting the \
             debtor off, not a claim that the work was done (§4)"
                .into(),
        ));
    }
    let reason = match &args.reason {
        Some(reason) => Some(non_blank(reason, "--reason")?),
        None => None,
    };
    Ok(Outcome::Released(reason))
}

// ---------------------------------------------------------------- correct

fn correct(args: CorrectArgs) -> Result<(), Fail> {
    let by = non_blank(&args.by, "--by")?;
    let reason = non_blank(&args.reason, "--reason")?;
    let meta = meta_flag(args.meta.as_deref())?;
    let outcome = match args.outcome.as_str() {
        "satisfied" => CorrectAs::Satisfied,
        "cancelled" => CorrectAs::Cancelled,
        "released" => CorrectAs::Released,
        "lapsed" => CorrectAs::Lapsed,
        "refused" => CorrectAs::Refused,
        _ => unreachable!("clap validates --as"),
    };
    let evidence = if outcome == CorrectAs::Satisfied {
        if args.evidence.is_empty() {
            return Err(Fail::Usage(
                "--as satisfied requires at least one --evidence REF (§4): a claim that work was done must point outward. Nothing was appended".into(),
            ));
        }
        let mut references = Vec::with_capacity(args.evidence.len());
        for reference in &args.evidence {
            let reference = reference.trim();
            if reference.is_empty() {
                return Err(Fail::Usage(
                    "an --evidence value is empty: evidence must point at something another party could inspect (§4). Nothing was appended".into(),
                ));
            }
            references.push(reference.to_string());
        }
        Some(references)
    } else {
        if !args.evidence.is_empty() {
            return Err(Fail::Usage(format!(
                "--evidence is not accepted with --as {} (§4): only satisfaction claims carry evidence. Nothing was appended",
                outcome.as_str()
            )));
        }
        None
    };

    let supplied_ts = supplied_timestamp(args.ts.as_deref())?;
    let (writer, events) = read_ledger(&args.id, "correct")?;
    let now = now_to_the_second();
    let (event_ts, source) = supplied_ts.unwrap_or_else(|| (now.to_string(), "cli"));
    {
        let folded = fold(&events, now);
        let view = folded
            .get(&args.id)
            .ok_or_else(|| unknown_id(&args.id, "correct"))?;
        let winner = view.resolution.and_then(Event::resolution).ok_or_else(|| {
            Fail::Op(format!(
                "`{}` is unresolved: `pinki correct` requires a winning resolve (§4). Nothing was appended",
                args.id
            ))
        })?;
        if by != winner.by() {
            return Err(Fail::Op(format!(
                "`{by}` may not correct `{}`: only `{}` (the winning resolve's `by`) may relabel its outcome (§4, same-author rule). Nothing was appended",
                args.id,
                winner.by()
            )));
        }
        if view.state.as_str() == outcome.as_str() {
            drop(writer);
            println!(
                "`{}` is already {}: correction is a no-op (§4); nothing was appended",
                args.id,
                outcome.as_str()
            );
            return Ok(());
        }
    }

    let event = Event::new(
        event_ts,
        EventBody::correction(&args.id, outcome, by, reason, evidence).with_meta(meta),
    )
    .with_source(source);
    let state = writer.append(events, event, now)?;
    report(state, &args.id);
    Ok(())
}

// ---------------------------------------------------------------- assess

fn assess(args: AssessArgs) -> Result<(), Fail> {
    let observer = non_blank(&args.observer, "--observer")?;
    let note = match &args.note {
        Some(note) => Some(non_blank(note, "--note")?),
        None => None,
    };
    let supersedes = match &args.supersedes {
        Some(reference) => Some(non_blank(reference, "--supersedes")?),
        None => None,
    };
    if args.retracted && supersedes.is_none() {
        return Err(Fail::Usage(
            "--retracted requires --supersedes TS: a retraction withdraws one of your own \
             earlier assessments, so it has to name which one — by its `ts`, as `pinki show` \
             prints it. Nothing was appended"
                .into(),
        ));
    }
    let state = if args.retracted { RETRACTED } else { VIOLATED };
    let meta = meta_flag(args.meta.as_deref())?;

    let supplied_ts = supplied_timestamp(args.ts.as_deref())?;
    let (writer, events) = read_ledger(&args.id, "assess")?;
    let now = now_to_the_second();
    let (event_ts, source) = supplied_ts.unwrap_or_else(|| (now.to_string(), "cli"));

    // An already-resolved promise may still be assessed. §4: an assessment is "never
    // terminal", and §3 wants contradicting judgments visible rather than suppressed
    // by whoever wrote first. `show` marks one made after the resolution; it is never
    // refused for it.
    {
        let folded = fold(&events, now);
        let view = folded
            .get(&args.id)
            .ok_or_else(|| unknown_id(&args.id, "assess"))?;
        if let Some(reference) = &supersedes {
            check_supersedes(view, &observer, reference)?;
        }
        check_assessment_timestamp(&events, &args.id, &observer, &event_ts)?;
    }

    let event = Event::new(
        event_ts,
        EventBody::assessment(&args.id, state, observer, note, supersedes).with_meta(meta),
    )
    .with_source(source);
    let state = writer.append(events, event, now)?;

    report(state, &args.id);
    Ok(())
}

/// A timestamp and observer must name at most one assessment of a promise.
fn check_assessment_timestamp(
    events: &[Event],
    id: &str,
    observer: &str,
    now_ts: &str,
) -> Result<(), Fail> {
    let second = Timestamp::from_str(now_ts)
        .map(|ts| ts.as_second())
        .unwrap_or_default();
    if events.iter().any(|event| {
        Timestamp::from_str(&event.ts).is_ok_and(|ts| ts.as_second() == second)
            && matches!(
                &event.body,
                EventBody::Assess { promise, observer: author, .. }
                    if promise == id && author == observer
            )
    }) {
        return Err(Fail::Op(format!(
            "{observer} already assessed `{id}` at {now_ts}: timestamps have one-second \
             precision, so another assessment now would share its reference and could not \
             be superseded unambiguously. Retry in a second. Nothing was appended"
        )));
    }
    Ok(())
}

/// The `--supersedes` rules, checked before anything is appended.
///
/// The reference is a prior assessment's `ts`, read together with `--observer`: an
/// observer may supersede **its own** judgment and nobody else's (§3). So the refusals,
/// in the order a writer is likely to meet them:
///
/// - the `ts` names only somebody else's assessment — refused, citing the rule;
/// - it names nothing of this observer's — refused, listing what it could name;
/// - it names two of this observer's (two assessments in one second) — refused as
///   ambiguous, rather than guessing which one was meant;
/// - it names one already superseded — refused, pointing at the line that replaced it,
///   so a chain of corrections stays a chain.
///
/// All four are operational (exit 1): the command is well formed, and the ledger is
/// what says no. The fold enforces the first rule independently — it only ever matches
/// a `supersedes` against the same observer's lines — so a looser writer cannot get
/// round it either; this is where the writer gets told why.
fn check_supersedes(view: &PromiseView, observer: &str, reference: &str) -> Result<(), Fail> {
    let id = view.id();
    let author_of = |event: &Event| match &event.body {
        EventBody::Assess { observer, .. } => Some(observer.clone()),
        _ => None,
    };
    let at_ts: Vec<_> = view
        .assessments
        .iter()
        .filter(|assessed| assessed.event.ts == reference)
        .collect();
    let own: Vec<_> = at_ts
        .iter()
        .filter(|assessed| author_of(assessed.event).as_deref() == Some(observer))
        .collect();

    if own.is_empty() && !at_ts.is_empty() {
        let mut others: Vec<String> = at_ts
            .iter()
            .filter_map(|assessed| author_of(assessed.event))
            .collect();
        others.sort();
        others.dedup();
        return Err(Fail::Op(format!(
            "the assessment of `{id}` at {reference} is {}'s, not {observer}'s: an assessment \
             may be superseded only by its own author (same author only, §3) — an observer \
             may never erase another's judgment. To disagree with it, publish your own \
             assessment without --supersedes; `pinki show` lists both. Nothing was appended",
            others.join(", ")
        )));
    }

    if own.is_empty() {
        let mine: Vec<&str> = view
            .assessments
            .iter()
            .filter(|assessed| author_of(assessed.event).as_deref() == Some(observer))
            .map(|assessed| assessed.event.ts.as_str())
            .collect();
        let known = if mine.is_empty() {
            format!("{observer} has published no assessment of `{id}` at all")
        } else {
            format!(
                "{observer}'s assessments of `{id}` are at {}",
                mine.join(", ")
            )
        };
        return Err(Fail::Op(format!(
            "--supersedes {reference} names no assessment of `{id}` by {observer}: the \
             reference is the prior assessment's `ts`, exactly as `pinki show {id}` prints \
             it, and {known}. Nothing was appended"
        )));
    }

    if own.len() > 1 {
        return Err(Fail::Op(format!(
            "--supersedes {reference} is ambiguous: {observer} published {} assessments of \
             `{id}` at that second, and pinki will not guess which one you mean. Nothing was \
             appended",
            own.len()
        )));
    }

    if let Some(later) = own[0].superseded_by {
        return Err(Fail::Op(format!(
            "{observer}'s assessment of `{id}` at {reference} is already superseded, by the \
             one at {}. Supersede that one instead, so the corrections read as one chain. \
             Nothing was appended",
            later.ts
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- ls

/// One `ls --json` row: the §1 record's fields, plus the computed state.
///
/// Flattened rather than nested so a consumer reads `.[0].until` and `.[0].state`
/// side by side, and serialized straight to a string so the record keeps §1's field
/// order with `state` appended.
///
/// The record is the *current* one — `until` is the latest horizon, not the declared
/// one, for the same reason the state beside it is computed against that horizon. The
/// deadline history is `show`'s to render.
#[derive(Serialize)]
struct Row<'a> {
    #[serde(flatten)]
    record: Cow<'a, Promise>,
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    state: &'static str,
    /// The horizon `state` is judged against, once `within` has produced one. Absent
    /// before the antecedent is satisfied and for a promise with no `within`.
    #[serde(skip_serializing_if = "Option::is_none")]
    effective_until: Option<String>,
}

/// A tree row has the same record and state as flat `ls`; only the presentation
/// adds children and, for a dangling edge, a marker.
#[derive(Serialize)]
struct TreeRow<'a> {
    #[serde(flatten)]
    row: Row<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unknown_antecedent: Option<&'a str>,
    children: Vec<TreeRow<'a>>,
}

/// A reverse-edge result. Depth one waits directly on the requested promise.
#[derive(Serialize)]
struct WaiterRow<'a> {
    #[serde(flatten)]
    row: Row<'a>,
    depth: usize,
}

fn row<'a>(view: &PromiseView<'a>) -> Row<'a> {
    Row {
        record: view.current_record(),
        ts: view.horizons[0].ts,
        source: view.horizons[0].source,
        state: view.state.as_str(),
        effective_until: view.effective_until.clone(),
    }
}

/// The horizon column of `ls` text and `ls --tree`: the current `until`, and the
/// effective horizon after it once `within` has produced one. A row without `within`
/// prints exactly the `until`.
fn until_label(view: &PromiseView<'_>) -> String {
    match &view.effective_until {
        Some(effective) => format!("{} (effective {effective})", view.until()),
        None => view.until().to_string(),
    }
}

fn graph_roots<'a>(folded: &Fold<'a>, allowed: &HashSet<&str>) -> Vec<&'a str> {
    folded
        .iter()
        .filter(|view| {
            allowed.contains(view.id())
                && view
                    .record
                    .on
                    .as_deref()
                    .is_none_or(|on| !allowed.contains(on))
        })
        .map(PromiseView::id)
        .collect()
}

fn tree_json<'a>(visits: &[GraphVisit<'_, 'a>], folded: &Fold<'a>) -> Vec<TreeRow<'a>> {
    let mut built: HashMap<&str, Vec<TreeRow<'a>>> = HashMap::new();
    let mut roots = Vec::new();
    // Reverse pre-order is post-order for each subtree. Each child is complete when
    // its parent is built, without recursion or a second graph traversal.
    for visit in visits.iter().rev() {
        let view = visit.view;
        let mut children = built.remove(view.id()).unwrap_or_default();
        children.reverse();
        let node = TreeRow {
            row: row(view),
            unknown_antecedent: view
                .record
                .on
                .as_deref()
                .filter(|on| folded.get(on).is_none()),
            children,
        };
        if visit.depth == 0 {
            roots.push(node);
        } else if let Some(on) = view.record.on.as_deref() {
            built.entry(on).or_default().push(node);
        }
    }
    roots.reverse();
    roots
}

fn print_graph_rows(visits: &[GraphVisit<'_, '_>], folded: &Fold<'_>) {
    for visit in visits {
        let view = visit.view;
        let indent = "  ".repeat(visit.depth);
        let missing = view
            .record
            .on
            .as_deref()
            .filter(|on| folded.get(on).is_none())
            .map(|on| format!(" [unknown antecedent: {on}]"))
            .unwrap_or_default();
        println!(
            "{indent}{}  {}  {}  {} -> {}  {}{missing}",
            view.id(),
            state_label(view),
            until_label(view),
            view.record.by,
            view.record.to,
            ellipsize(&view.record.promise, 56),
        );
    }
}

fn ls(args: LsArgs) -> Result<(), Fail> {
    let scope = args.scope();
    let open_only = match &scope {
        Scope::Open | Scope::Overdue => true,
        Scope::State(state) => matches!(state.as_str(), "conditional" | "detached" | "overdue"),
        Scope::All => false,
    };
    let (events, total) = if open_only {
        ledger::read_open().map_err(|e| Fail::Op(e.to_string()))?
    } else {
        (read_existing_ledger()?, None)
    };
    let folded = fold(&events, now_to_the_second());
    let total = total.unwrap_or_else(|| folded.len());
    let rows: Vec<&PromiseView> = folded
        .iter()
        .filter(|view| match scope {
            // `--open` is §5's "everything not in a terminal state".
            Scope::Open => view.state.is_open(),
            Scope::Overdue => view.state == State::Overdue,
            Scope::All => true,
            Scope::State(ref state) => view.state.as_str() == state,
        })
        // Orthogonal to the state filter, and exact: `by` and `to` are card
        // identities, and pinki resolves nothing (§6).
        .filter(|view| args.by.as_deref().is_none_or(|by| view.record.by == by))
        .filter(|view| args.to.as_deref().is_none_or(|to| view.record.to == to))
        .collect();

    if args.tree {
        let allowed: HashSet<&str> = rows.iter().map(|view| view.id()).collect();
        let roots = graph_roots(&folded, &allowed);
        let visits = folded.walk(&roots, &allowed, true);
        if args.json {
            println!("{}", encode(&tree_json(&visits, &folded))?);
        } else if visits.is_empty() {
            print_empty_ls(total);
        } else {
            print_graph_rows(&visits, &folded);
        }
        return Ok(());
    }

    if !args.json && rows.is_empty() {
        // Silence would be ambiguous here: an empty ledger and a filter that hid
        // everything look identical on stdout. The note goes to stderr so the table
        // stays exactly as machine-readable as it was, and the exit code stays 0 —
        // nobody having promised anything is a legitimate state, not an error. The
        // file exists to get here; a missing one already failed in the read above.
        print_empty_ls(total);
        return Ok(());
    }

    flat(&rows, args.json, |line| println!("{line}"))
}

pub(crate) fn flat(
    rows: &[&PromiseView],
    json: bool,
    mut emit: impl FnMut(fmt::Arguments<'_>),
) -> Result<(), Fail> {
    if json {
        let json: Vec<Row> = rows.iter().map(|view| row(view)).collect();
        // An empty ledger prints `[]` and exits 0: nobody has promised anything, which
        // is a legitimate state and not an error.
        emit(format_args!("{}", encode(&json)?));
        return Ok(());
    }

    let id_width = width(rows.iter().map(|view| view.id()));
    let labels: Vec<String> = rows.iter().map(|view| state_label(view)).collect();
    let state_width = width(labels.iter().map(String::as_str));
    let untils: Vec<String> = rows.iter().map(|view| until_label(view)).collect();
    let until_width = width(untils.iter().map(String::as_str));
    let parties: Vec<String> = rows
        .iter()
        .map(|view| format!("{} -> {}", view.record.by, view.record.to))
        .collect();
    let party_width = width(parties.iter().map(String::as_str));

    for (((view, party), label), until) in rows.iter().zip(parties.iter()).zip(&labels).zip(&untils)
    {
        emit(format_args!(
            "{:<id_width$}  {:<state_width$}  {:<until_width$}  {:<party_width$}  {}",
            view.id(),
            label,
            until,
            party,
            ellipsize(&view.record.promise, 56),
        ));
    }
    Ok(())
}

fn print_empty_ls(total: usize) {
    if total == 0 {
        eprintln!(
            "pinki: the ledger at {} holds no promises",
            ledger::absolute_path().display()
        );
    } else {
        eprintln!(
            "pinki: no promises match; the ledger holds {} — `pinki ls --all` shows every state",
            total
        );
    }
}

// ---------------------------------------------------------------- show

/// CLI-only additions. A2A retains its existing detail projection.
#[derive(Serialize)]
struct ShowDetail<'a> {
    #[serde(flatten)]
    detail: Detail<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_time: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dependents: Vec<Dependent<'a>>,
}

#[derive(Serialize)]
pub(crate) struct Dependent<'a> {
    id: &'a str,
    by: &'a str,
    state: &'static str,
}

pub(crate) fn dependents<'a>(folded: &Fold<'a>, id: &str) -> Vec<Dependent<'a>> {
    folded
        .dependents(id)
        .map(|view| Dependent {
            id: view.id(),
            by: &view.record.by,
            state: view.state.as_str(),
        })
        .collect()
}

pub(crate) fn moved_after_dependents(
    folded: &Fold<'_>,
    id: &str,
    horizon: &Horizon<'_>,
) -> Option<bool> {
    folded
        .moved_after_dependents(id, horizon)
        .filter(|moved| *moved)
}

fn state_label(view: &PromiseView<'_>) -> String {
    match view.on_time() {
        Some(true) => "satisfied (on time)".to_string(),
        Some(false) => "satisfied (late)".to_string(),
        None => view.state.to_string(),
    }
}

/// `show --json`: the record, the computed state, every horizon, how it ended, and
/// every judgment.
#[derive(Serialize)]
struct Detail<'a> {
    #[serde(flatten)]
    record: Cow<'a, Promise>,
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    state: &'static str,
    /// The horizon `state` is judged against once `within` has produced one: the earlier
    /// of `until` and the time the antecedent first read satisfied (or the dependent's
    /// own declaration, if later) plus `within`. Absent before that, and absent for a
    /// promise with no `within`. A sibling of `state`, not part of the record.
    #[serde(skip_serializing_if = "Option::is_none")]
    effective_until: Option<&'a str>,
    /// Every deadline this promise has had, in log order — the declaration first, then
    /// one entry per `amend`. Always at least one, and its last entry's `until` is the
    /// `until` above.
    ///
    /// The declaration is *in* this list rather than left implicit, because a list of
    /// amendments alone would lose the horizon the promise was born with — and "the
    /// deadline history stays auditable" is the whole reason §4 has an `amend` event
    /// instead of a re-declaration.
    horizons: Vec<HorizonJson<'a>>,
    /// `null` until somebody resolves it — the field is always present so a consumer
    /// can test it rather than probe for it.
    resolution: Option<ResolutionJson<'a>>,
    /// Corrections in log order. The original resolution remains above.
    corrections: Vec<CorrectionJson<'a>>,
    /// Every assessment naming this promise, in log order. Two contradicting ones both
    /// appear: §3, "that is not a bug in pinki; it is the actual state of the world."
    assessments: Vec<AssessmentJson<'a>>,
}

#[derive(Serialize)]
struct HorizonJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    moved_after_dependents: Option<bool>,
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    until: &'a str,
    by: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    /// The `amend` event's own provenance. Absent on the declaration, whose provenance
    /// is the record's `meta` and is already printed with the record.
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Meta>,
}

#[derive(Serialize)]
struct ResolutionJson<'a> {
    #[serde(rename = "as")]
    kind: &'a str,
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    by: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
    /// The resolve event's own provenance, handed back exactly as the log holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Meta>,
}

#[derive(Serialize)]
struct CorrectionJson<'a> {
    #[serde(rename = "as")]
    kind: &'a str,
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    by: &'a str,
    reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Meta>,
}

#[derive(Serialize)]
struct AssessmentJson<'a> {
    ts: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    state: &'a str,
    observer: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
    /// The `ts` of the same observer's earlier assessment this one replaces, as the
    /// log carries it. Absent when it replaces nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<&'a str>,
    /// The `ts` of the same observer's later assessment that replaced this one, or
    /// `null` while the observer stands by it. Always present, like `resolution`, so a
    /// consumer tests it rather than probes for it.
    superseded_by: Option<&'a str>,
    /// Was this assessment appended after the promise's resolution? `false` on an
    /// unresolved promise. A post-resolution assessment is accepted like any other —
    /// this marks it, so it never reads as a judgment of a promise still open.
    after_resolution: bool,
    /// The assess event's own provenance.
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Meta>,
}

fn detail<'a>(view: &'a PromiseView<'a>) -> Detail<'a> {
    let resolution = view.resolution.and_then(|event| {
        let note = match &event.body {
            EventBody::Resolve { note, .. } => note.as_deref(),
            _ => None,
        };
        // `kind` and `by` are the same question for all three outcomes — §4 puts them
        // on every resolve — so they come off the accessors; only the payload differs.
        view.resolution_kind().map(|resolution| match resolution {
            Resolution::Satisfied { evidence, .. } => ResolutionJson {
                kind: resolution.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by: resolution.by(),
                evidence: Some(evidence.as_slice()),
                reason: None,
                note,
                meta: event.meta(),
            },
            Resolution::Cancelled { reason, .. } => ResolutionJson {
                kind: resolution.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by: resolution.by(),
                evidence: None,
                reason: Some(reason.as_str()),
                note,
                meta: event.meta(),
            },
            Resolution::Released { reason, .. } => ResolutionJson {
                kind: resolution.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by: resolution.by(),
                evidence: None,
                reason: reason.as_deref(),
                note,
                meta: event.meta(),
            },
            Resolution::Lapsed { reason, .. } => ResolutionJson {
                kind: resolution.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by: resolution.by(),
                evidence: None,
                reason: reason.as_deref(),
                note,
                meta: event.meta(),
            },
            Resolution::Refused { reason, .. } => ResolutionJson {
                kind: resolution.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by: resolution.by(),
                evidence: None,
                reason: Some(reason.as_str()),
                note,
                meta: event.meta(),
            },
        })
    });

    let horizons: Vec<HorizonJson> = view
        .horizons
        .iter()
        .map(|horizon| HorizonJson {
            moved_after_dependents: None,
            ts: horizon.ts,
            source: horizon.source,
            until: horizon.until,
            by: horizon.by,
            reason: horizon.reason,
            meta: horizon.meta,
        })
        .collect();

    let corrections: Vec<CorrectionJson> = view
        .corrections
        .iter()
        .filter_map(|event| match &event.body {
            EventBody::Correct {
                outcome,
                by,
                reason,
                evidence,
                ..
            } => Some(CorrectionJson {
                kind: outcome.as_str(),
                ts: &event.ts,
                source: event.source.as_deref(),
                by,
                reason,
                evidence: evidence.as_deref(),
                meta: event.meta(),
            }),
            _ => None,
        })
        .collect();

    let assessments: Vec<AssessmentJson> = view
        .assessments
        .iter()
        .filter_map(|assessed| match &assessed.event.body {
            EventBody::Assess {
                state,
                observer,
                note,
                supersedes,
                meta,
                ..
            } => Some(AssessmentJson {
                ts: &assessed.event.ts,
                source: assessed.event.source.as_deref(),
                state,
                observer,
                note: note.as_deref(),
                supersedes: supersedes.as_deref(),
                superseded_by: assessed.superseded_by.map(|later| later.ts.as_str()),
                after_resolution: assessed.after_resolution,
                meta: meta.as_ref(),
            }),
            _ => None,
        })
        .collect();
    Detail {
        record: view.current_record(),
        ts: view.horizons[0].ts,
        source: view.horizons[0].source,
        state: view.state.as_str(),
        effective_until: view.effective_until.as_deref(),
        horizons,
        resolution,
        corrections,
        assessments,
    }
}

fn show(args: ShowArgs) -> Result<(), Fail> {
    let events = read_existing_ledger()?;
    let now = now_to_the_second();
    let folded = fold(&events, now);
    let view = folded
        .get(&args.id)
        .ok_or_else(|| unknown_id(&args.id, "show"))?;

    if args.waiters {
        let allowed: HashSet<&str> = folded.iter().map(PromiseView::id).collect();
        let visits = folded.walk(&[view.id()], &allowed, false);
        let waiters = &visits[1..];
        if args.json {
            let rows: Vec<WaiterRow> = waiters
                .iter()
                .map(|visit| WaiterRow {
                    row: row(visit.view),
                    depth: visit.depth,
                })
                .collect();
            println!("{}", encode(&rows)?);
        } else {
            print_graph_rows(waiters, &folded);
        }
        return Ok(());
    }

    let mut detail = detail(view);
    for (output, horizon) in detail.horizons.iter_mut().zip(&view.horizons).skip(1) {
        output.moved_after_dependents = moved_after_dependents(&folded, view.id(), horizon);
    }
    let dependents = dependents(&folded, view.id());
    // The superseding line's own state, for the text block: "superseded by <ts>
    // (retracted)" says whether the observer corrected itself or withdrew.
    let superseding_state: Vec<Option<&str>> = view
        .assessments
        .iter()
        .map(|assessed| {
            assessed.superseded_by.and_then(|later| match &later.body {
                EventBody::Assess { state, .. } => Some(state.as_str()),
                _ => None,
            })
        })
        .collect();

    if args.json {
        println!(
            "{}",
            encode(&ShowDetail {
                detail,
                on_time: view.on_time(),
                dependents,
            })?
        );
        return Ok(());
    }

    let Detail {
        horizons,
        resolution,
        corrections,
        assessments,
        ..
    } = detail;

    println!("{}  {}", view.id(), state_label(view));
    println!("  promise      {}", view.record.promise);
    println!("  by           {}", view.record.by);
    println!("  to           {}", view.record.to);
    if let Some(on) = &view.record.on {
        println!("  on           {on}");
    }
    println!("  until        {}", view.until());
    if let Some(within) = &view.record.within {
        println!("  within       {within} after the antecedent is satisfied");
        if let Some(effective) = &view.effective_until {
            println!("  effective    {effective}");
        }
    }
    if view.horizons[0].source == Some("supplied") {
        println!("  declared     {} (supplied)", view.horizons[0].ts);
    }
    if let Some(task) = &view.record.task {
        println!("  task         {task}");
    }
    if let Some(meta) = &view.record.meta {
        // One line, as JSON, and only when there is one. pinki does not know what any
        // of these keys mean, so it does not pretend to lay them out.
        println!("  meta         {}", one_line(meta));
    }

    if !dependents.is_empty() {
        println!("  dependents");
        for dependent in &dependents {
            println!(
                "    {}  {}  {}",
                dependent.id, dependent.by, dependent.state
            );
        }
    }

    // Only printed when the deadline actually moved: an unamended promise has exactly
    // one horizon, and a list of one is noise. When it did move, every horizon is here
    // in order — §4: the deadline history stays auditable, which is the difference
    // between amending and re-declaring.
    if !view.amendments().is_empty() {
        println!("  horizons");
        for (index, horizon) in horizons.iter().enumerate() {
            let mut note = if index == 0 {
                "  (declared)".to_string()
            } else {
                horizon
                    .reason
                    .map(|reason| format!("  {reason}"))
                    .unwrap_or_default()
            };
            if horizon.moved_after_dependents == Some(true) {
                note.push_str("  (moved after dependents)");
            }
            println!(
                "    {}  {}  {}{note}{}",
                horizon.ts,
                horizon.until,
                horizon.by,
                if index > 0 && horizon.source == Some("supplied") {
                    "  (supplied)"
                } else {
                    ""
                }
            );
            if let Some(meta) = horizon.meta {
                println!("      meta     {}", one_line(meta));
            }
        }
    }

    match &resolution {
        Some(resolution) => {
            println!(
                "  resolution   {} at {} by {}{}",
                resolution.kind,
                resolution.ts,
                resolution.by,
                if resolution.source == Some("supplied") {
                    " (supplied)"
                } else {
                    ""
                }
            );
            if let Some(source) = resolution.source {
                println!("    source     {source}");
            }
            if let Some(evidence) = resolution.evidence {
                for reference in evidence {
                    println!("    evidence   {reference}");
                }
            }
            if let Some(reason) = resolution.reason {
                println!("    reason     {reason}");
            }
            if let Some(note) = resolution.note {
                println!("    note       {note}");
            }
            if let Some(meta) = resolution.meta {
                println!("    meta       {}", one_line(meta));
            }
        }
        None => println!("  resolution   (unresolved)"),
    }

    if !corrections.is_empty() {
        println!("  corrections");
        for correction in &corrections {
            println!(
                "    {} at {} by {}{}",
                correction.kind,
                correction.ts,
                correction.by,
                if correction.source == Some("supplied") {
                    " (supplied)"
                } else {
                    ""
                }
            );
            if let Some(source) = correction.source {
                println!("      source   {source}");
            }
            println!("      reason   {}", correction.reason);
            if let Some(evidence) = correction.evidence {
                for reference in evidence {
                    println!("      evidence {reference}");
                }
            }
            if let Some(meta) = correction.meta {
                println!("      meta     {}", one_line(meta));
            }
        }
    }

    if assessments.is_empty() {
        println!("  assessments  (none)");
    } else {
        println!("  assessments");
        for (assessment, later_state) in assessments.iter().zip(superseding_state) {
            let note = assessment
                .note
                .map(|n| format!("  {n}"))
                .unwrap_or_default();
            println!(
                "    {}  {}  {}{note}{}",
                assessment.ts,
                assessment.state,
                assessment.observer,
                if assessment.source == Some("supplied") {
                    "  (supplied)"
                } else {
                    ""
                }
            );
            // Its standing, one line each and only when there is something to say: an
            // unresolved promise with no supersedes prints exactly what it always did.
            // Once the promise is resolved, every assessment says which side of the
            // resolution it was made on, because the two used to read alike (issue #4).
            if resolution.is_some() {
                let side = if assessment.after_resolution {
                    "after resolution"
                } else {
                    "before resolution"
                };
                println!("      made     {side}");
            }
            if let Some(prior) = assessment.supersedes {
                println!("      replaces {prior}");
            }
            if let Some(later) = assessment.superseded_by {
                let state = later_state.map(|s| format!(" ({s})")).unwrap_or_default();
                println!("      superseded by {later}{state}");
            }
            if let Some(meta) = assessment.meta {
                println!("      meta     {}", one_line(meta));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- a2a

fn a2a_card(ext: A2aExt) -> Result<(), Fail> {
    // Nothing on stderr, nothing but JSON on stdout — these two verbs are meant to be
    // piped into an A2A client, and prose in the pipe is a bug.
    println!(
        "{}",
        match ext {
            A2aExt::V0 => a2a::card(),
            A2aExt::V1 => a2a::card_v1(),
        }
        .map_err(|e| Fail::Op(format!("could not encode the AgentCard block: {e}")))?
    );
    Ok(())
}

fn a2a_task(
    ids: &[String],
    node: Option<&str>,
    seat: Option<&str>,
    ext: A2aExt,
    supplied_now: Option<&str>,
) -> Result<(), Fail> {
    if ext == A2aExt::V0 && ids.len() != 1 {
        return Err(Fail::Usage("--ext v0 requires exactly one ID".into()));
    }
    if ext == A2aExt::V0 && (node.is_some() || seat.is_some()) {
        return Err(Fail::Usage(
            "--node and --seat apply to v1 only; drop them with --ext v0".into(),
        ));
    }
    let address = if ext == A2aExt::V1 {
        let seat = seat.ok_or_else(|| Fail::Usage("a2a task v1 requires --seat SEAT".into()))?;
        validate_address_part("seat", seat)?;
        let node = match node {
            Some(value) => value.to_owned(),
            None => match std::env::var("PINKI_NODE") {
                Ok(value) => value,
                Err(std::env::VarError::NotPresent) => short_hostname()?,
                Err(err) => {
                    return Err(Fail::Usage(format!("PINKI_NODE is not valid text: {err}")))
                }
            },
        };
        validate_address_part("node", &node)?;
        if node.parse::<IpAddr>().is_ok()
            || (node.split('.').count() == 4
                && node
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())))
        {
            return Err(Fail::Usage(format!(
                "node `{node}` looks like an IP address; use a host name"
            )));
        }
        Some((node, seat))
    } else {
        None
    };
    let instant = match supplied_now {
        Some(value) => Timestamp::from_str(value.trim()).map_err(|e| {
            Fail::Usage(format!(
                "--now `{value}` is not an ISO-8601 instant with an offset: {e}"
            ))
        })?,
        None => now_to_the_second(),
    };
    let now = Timestamp::from_second(instant.as_second()).unwrap_or(instant);
    let (events, contents) =
        ledger::read_existing_snapshot().map_err(|e| Fail::Op(e.to_string()))?;
    let ledger_ref = a2a::ledger_ref(&contents);
    let folded = fold(&events, now);
    let views: Vec<_> = ids
        .iter()
        .map(|id| folded.get(id).ok_or_else(|| unknown_id(id, "a2a task")))
        .collect::<Result<_, _>>()?;
    // `detail` is the shared base read model, without show/export-only facts.
    // Resolve every id before printing, so a missing id yields no partial metadata.
    let details: Vec<_> = views.iter().map(|view| detail(view)).collect();
    let encoded = match address {
        Some((node, seat)) => {
            let record_refs: Vec<String> = ids
                .iter()
                .map(|id| a2a::record_ref(&events, &contents, id))
                .collect();
            a2a::task_metadata_v1(
                &details,
                ids,
                &node,
                seat,
                &now.to_string(),
                &ledger_ref,
                &record_refs,
            )
        }
        None => a2a::task_metadata(&details[0], &now.to_string(), &ledger_ref),
    }
    .map_err(|e| Fail::Op(format!("could not encode the Task metadata block: {e}")))?;
    println!("{encoded}");
    Ok(())
}

fn validate_address_part(name: &str, value: &str) -> Result<(), Fail> {
    if value.is_empty() || value.contains(':') || value.chars().any(char::is_whitespace) {
        return Err(Fail::Usage(format!(
            "{name} must be non-empty and contain no colon or whitespace"
        )));
    }
    Ok(())
}

fn short_hostname() -> Result<String, Fail> {
    let output = ProcessCommand::new("hostname")
        .arg("-s")
        .output()
        .map_err(|e| Fail::Op(format!("cannot read short hostname: {e}")))?;
    if !output.status.success() {
        return Err(Fail::Op(
            "cannot read short hostname with `hostname -s`".into(),
        ));
    }
    String::from_utf8(output.stdout)
        .map(|name| name.trim_end_matches(['\r', '\n']).to_owned())
        .map_err(|e| Fail::Op(format!("short hostname is not UTF-8: {e}")))
}

// ---------------------------------------------------------------- shared

impl From<ledger::Error> for Fail {
    fn from(error: ledger::Error) -> Self {
        Fail::Op(error.to_string())
    }
}

/// These verbs require a declaration. A missing file contains none and
/// must stay absent on refusal.
fn read_ledger(id: &str, verb: &str) -> Result<(ledger::Writer, Vec<Event>), Fail> {
    match ledger::Writer::open(&ledger::path(), false) {
        Err(ledger::Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Err(unknown_id(id, verb))
        }
        result => Ok(result?),
    }
}

/// Read the ledger for a verb that only reads, or fail operationally. A missing file
/// is a failure, not an empty ledger: a read creates nothing, and "no promises" from a
/// directory that holds no ledger would be a false "you owe nothing".
pub(crate) fn read_existing_ledger() -> Result<Vec<Event>, Fail> {
    ledger::read_existing().map_err(|e| Fail::Op(e.to_string()))
}

/// `now`, truncated to the second.
///
/// §4's example timestamps are `2026-08-28T20:14:03Z`. Nanoseconds would be
/// precision pinki has no use for — the fold never compares event timestamps — and a
/// ledger is meant to be read by a human with `less`.
fn now_to_the_second() -> Timestamp {
    let now = Timestamp::now();
    Timestamp::from_second(now.as_second()).unwrap_or(now)
}

/// Allow small clock disagreement during import, without accepting future history.
const MAX_FUTURE_SKEW_SECONDS: i64 = 300;

/// Check supplied history before locking. Stamp live events after the wait.
fn supplied_timestamp(supplied: Option<&str>) -> Result<Option<(String, &'static str)>, Fail> {
    let Some(raw) = supplied else {
        return Ok(None);
    };
    let now = now_to_the_second();
    let parsed = Timestamp::from_str(raw.trim()).map_err(|e| {
        Fail::Usage(format!(
            "--ts `{raw}` is not an ISO-8601 instant: {e}. An event timestamp needs an offset (§4). Nothing was appended"
        ))
    })?;
    let limit = Timestamp::from_second(now.as_second() + MAX_FUTURE_SKEW_SECONDS).unwrap_or(now);
    if parsed > limit {
        return Err(Fail::Usage(format!(
            "--ts `{raw}` is more than five minutes in the future: supplied history may be past, \
             but pinki allows only 300 seconds of clock skew (§4, timestamp provenance). Nothing was appended"
        )));
    }
    // Assessment references have one-second precision (§7). Store all new events at
    // that precision so two spellings of the same instant cannot create two names.
    let second = Timestamp::from_second(parsed.as_second()).unwrap_or(parsed);
    Ok(Some((second.to_string(), "supplied")))
}

/// What every mutating verb prints: the id, a tab, and the state the ledger now folds
/// to. One line, two fields, `cut -f1`-able.
fn report(state: Option<State>, id: &str) {
    let state = state.map(State::as_str).unwrap_or("unknown");
    println!("{id}\t{state}");
}

/// An id nothing in the ledger declares.
///
/// The hint is narrow on purpose. Since §1 admits a caller's own id, "this does not
/// look like a pinki id" is no longer evidence of anything — a fleet's own id space is
/// a perfectly good id here. The one shape that still earns a remark is an id wearing
/// the reserved `pnk_` prefix without being a minted one: that one could never have
/// been declared, by any route, so it is a typo rather than a lookup miss.
fn unknown_id(id: &str, verb: &str) -> Fail {
    let hint = if id.starts_with(id::PREFIX) && !id::is_well_formed(id) {
        format!(
            " (and `{id}` could never have been declared: `{}` is reserved for minted ids, \
             which are the prefix plus exactly six lowercase hex digits)",
            id::PREFIX
        )
    } else {
        String::new()
    };
    Fail::Op(format!(
        "cannot {verb} `{id}`: nothing in {} declares it{hint}",
        ledger::path().display()
    ))
}

/// A flag the flag-mode `promise` cannot do without.
fn required_flag(value: Option<String>, flag: &str) -> Result<String, Fail> {
    value.ok_or_else(|| {
        Fail::Usage(format!(
            "{flag} is required: pinki promise TEXT --by WHO --to WHO --until ISO"
        ))
    })
}

/// Trim, and refuse the empty string. Whitespace is not a value.
fn non_blank(value: &str, what: &str) -> Result<String, Fail> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Fail::Usage(format!("{what} is empty")));
    }
    Ok(trimmed.to_string())
}

/// Parse `--until` as an instant, and store it normalized.
///
/// §1 requires a deadline and §3 computes `overdue` by comparing it to `now`, so a
/// deadline pinki cannot parse is not a deadline. A naive datetime is the interesting
/// rejection: `2026-09-01T17:00:00` names a wall clock somewhere unstated, and two
/// readers in different zones would compute different answers from it — which is
/// exactly what §3's "any two implementations produce the same answer" forbids.
fn parse_until(until: &str) -> Result<String, Fail> {
    let trimmed = until.trim();
    Timestamp::from_str(trimmed)
        .map(|t| t.to_string())
        .map_err(|e| {
            Fail::Usage(format!(
                "--until `{trimmed}` is not an ISO-8601 instant: {e}\n\
             a deadline must name an unambiguous moment, so it needs an offset — try \
             `2026-09-01T17:00Z`, `2026-09-01T17:00:00Z`, or `2026-09-01T10:00:00-07:00`"
            ))
        })
}

/// Parse `--within` and return the one canonical ISO-8601 duration to store.
///
/// `<int>s`, `<int>m`, `<int>h`, `<int>d` and `<int>w` are the short forms; an ISO-8601
/// duration (`PT24H`, `P2D`) is accepted too. Either way the stored text is
/// [`canonical_within`]'s. Zero, negative, fractions, commas, anything over 3650 days
/// and anything with years or months are usage errors — see [`crate::record::within_duration`].
fn parse_within(raw: &str) -> Result<String, Fail> {
    let trimmed = raw.trim();
    let usage = |why: String| {
        Fail::Usage(format!(
            "--within {why}\n\
             give a positive length of at most 3650 days as `30s`, `45m`, `24h`, `2d`, `1w` \
             or an ISO-8601 duration like `PT24H`. Months and years have no fixed length. \
             Nothing was appended"
        ))
    };
    let iso = match trimmed.char_indices().last() {
        Some((at, unit @ ('s' | 'm' | 'h' | 'd' | 'w' | 'S' | 'M' | 'H' | 'D' | 'W')))
            if at > 0 && trimmed[..at].bytes().all(|b| b.is_ascii_digit()) =>
        {
            let count = &trimmed[..at];
            match unit.to_ascii_lowercase() {
                's' => format!("PT{count}S"),
                'm' => format!("PT{count}M"),
                'h' => format!("PT{count}H"),
                'd' => format!("P{count}D"),
                _ => format!("P{count}W"),
            }
        }
        _ => trimmed.to_ascii_uppercase(),
    };
    canonical_within(&iso).map_err(|why| usage(format!("`{trimmed}`: {why}")))
}

/// The cap on one `meta` object, in bytes of its compact JSON form.
///
/// Generous on purpose — provenance is a handful of short keys, and 8 KiB is two
/// orders of magnitude more than that — but not unbounded. A ledger line is one line:
/// §4's "copy the file and you have copied the state" assumes a file a human can read
/// in `less` and a fold can walk cheaply, and an uncapped open door is how that stops
/// being true one `--meta "$(cat blob.json)"` at a time. Anything larger belongs
/// behind a reference *in* `meta` rather than inside it.
const MAX_META_BYTES: usize = 8 * 1024;

/// Parse a `--meta` flag's text as JSON. Shape is [`check_meta`]'s business.
fn parse_meta(text: &str) -> Result<serde_json::Value, Fail> {
    serde_json::from_str(text).map_err(|e| {
        Fail::Usage(format!(
            "--meta is not JSON: {e}\n\
             it takes one object, quoted for your shell — e.g. \
             --meta '{{\"by\":\"scheduler\",\"ref\":\"run-4131\"}}' (§1). Nothing was appended"
        ))
    })
}

/// Parse and check a `--meta` flag, if one was given.
fn meta_flag(text: Option<&str>) -> Result<Option<Meta>, Fail> {
    match text {
        Some(text) => Ok(Some(check_meta(&parse_meta(text)?)?)),
        None => Ok(None),
    }
}

/// §1's three rules for the one open door — object, non-empty, capped.
///
/// What is *inside* is never inspected: nesting, arrays, nulls, keys pinki has never
/// heard of are all fine, because opaque means opaque. These three are shape, not
/// content, and each exists for a reason a caller can check for themselves: a
/// non-object cannot be read key-by-key by a consumer that knows one key; an empty
/// object is `meta` offered and left empty, the same non-value `--reason "   "` is;
/// and the cap keeps a ledger line a line.
fn check_meta(value: &serde_json::Value) -> Result<Meta, Fail> {
    let object = match value {
        serde_json::Value::Object(object) => object,
        serde_json::Value::Null => return Err(not_an_object("null")),
        serde_json::Value::Bool(_) => return Err(not_an_object("a boolean")),
        serde_json::Value::Number(_) => return Err(not_an_object("a number")),
        serde_json::Value::String(_) => return Err(not_an_object("a string")),
        serde_json::Value::Array(_) => return Err(not_an_object("an array")),
    };

    if object.is_empty() {
        return Err(Fail::Usage(
            "`meta` is an empty object: that is provenance offered and left blank, not provenance \
             declined. Omit it entirely and no `meta` key is written at all (§1). Nothing was \
             appended"
                .into(),
        ));
    }

    let size = value.to_string().len();
    if size > MAX_META_BYTES {
        return Err(Fail::Usage(format!(
            "`meta` is {size} bytes of JSON, over the {MAX_META_BYTES}-byte cap (§1): a ledger \
             line is one line, and pinki will not let the open door turn the log into a blob \
             store. Put a reference in `meta` and keep the payload where it lives. Nothing was \
             appended"
        )));
    }

    Ok(object.clone())
}

/// The refusal every non-object `meta` earns, naming what arrived instead.
fn not_an_object(kind: &str) -> Fail {
    Fail::Usage(format!(
        "`meta` is {kind}, and §1 admits only an object there: a reader has to be able to take \
         the one key it understands and leave the rest alone, which is what makes `meta` safe to \
         ignore. Nothing was appended"
    ))
}

/// `meta` on one line, as JSON, for the human `show` block.
///
/// Goes through [`serde_json::Value`]'s `Display`, which is infallible — so a print
/// path never has to decide what to do with an encoding error it cannot get. The
/// clone is bounded: this runs once per printed block, on a value the edge capped.
fn one_line(meta: &Meta) -> String {
    serde_json::Value::Object(meta.clone()).to_string()
}

/// Pretty-printed JSON, straight to a string so struct field order survives.
fn encode<T: Serialize>(value: &T) -> Result<String, Fail> {
    serde_json::to_string_pretty(value)
        .map_err(|e| Fail::Op(format!("could not encode the output as JSON: {e}")))
}

/// The widest of a column's cells, in characters.
fn width<'a>(cells: impl Iterator<Item = &'a str>) -> usize {
    cells.map(|cell| cell.chars().count()).max().unwrap_or(0)
}

/// Truncate free text for the table, with an ASCII ellipsis.
///
/// The promise text is whatever a user wrote, so this counts characters rather than
/// bytes; pinki's own output stays ASCII, which is what keeps the columns aligned in
/// a terminal that does not agree with you about glyph widths.
fn ellipsize(text: &str, max: usize) -> String {
    let flattened: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if flattened.chars().count() <= max {
        return flattened;
    }
    let head: String = flattened.chars().take(max.saturating_sub(3)).collect();
    format!("{head}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assessment_timestamp_is_unique_per_promise_and_observer() {
        let at = "2026-09-02T09:00:00Z";
        let events = [Event::new(
            at,
            EventBody::assessment("pnk_a", VIOLATED, "watchdog", None, None),
        )];
        let err = check_assessment_timestamp(&events, "pnk_a", "watchdog", at).unwrap_err();
        assert_eq!(err.code(), 1);
        assert!(err.to_string().contains("Retry in a second"), "{err}");
        assert!(check_assessment_timestamp(&events, "pnk_a", "auditor", at).is_ok());
        assert!(check_assessment_timestamp(&events, "pnk_b", "watchdog", at).is_ok());
        assert!(
            check_assessment_timestamp(&events, "pnk_a", "watchdog", "2026-09-02T09:00:01Z")
                .is_ok()
        );
    }

    #[test]
    fn exit_codes_split_malformed_from_operational() {
        assert_eq!(Fail::Usage("x".into()).code(), 2);
        assert_eq!(Fail::Op("x".into()).code(), 1);
    }

    #[test]
    fn within_short_forms_are_stored_as_iso_durations() {
        for (given, stored) in [
            ("24h", "P1D"),
            ("45m", "PT45M"),
            ("2d", "P2D"),
            (" 24H ", "P1D"),
            ("pt24h", "P1D"),
            ("PT90M", "PT90M"),
            ("P2D", "P2D"),
            ("30s", "PT30S"),
            ("1w", "P7D"),
            ("90m", "PT90M"),
            ("48h", "P2D"),
        ] {
            assert_eq!(parse_within(given).unwrap(), stored, "{given:?}");
        }
    }

    #[test]
    fn within_is_stored_in_exactly_one_canonical_form() {
        // days, else hours, else minutes, else seconds; one spelling per length.
        for (given, stored) in [
            ("P1W", "P7D"),
            ("PT007H", "PT7H"),
            ("PT24H0M0S", "P1D"),
            ("PT86400S", "P1D"),
            ("P0DT24H", "P1D"),
            ("PT3600S", "PT1H"),
            ("PT120S", "PT2M"),
            ("PT90S", "PT90S"),
            ("P1DT12H", "PT36H"),
            ("PT1H30M", "PT90M"),
        ] {
            assert_eq!(parse_within(given).unwrap(), stored, "{given:?}");
        }
    }

    #[test]
    fn within_fractions_commas_and_over_the_cap_are_usage_errors() {
        for bad in [
            "PT1.5H",
            "PT1,5H",
            "P0.5D",
            "PT0.5S",
            "3651d",
            "P3651D",
            "PT87625H",
            "PT315360001S",
            "PT175307616H",
            "P7304484D",
        ] {
            let err = parse_within(bad).unwrap_err();
            assert!(matches!(err, Fail::Usage(_)), "{bad:?}");
        }
        // The cap itself is allowed.
        assert_eq!(parse_within("3650d").unwrap(), "P3650D");
        assert_eq!(parse_within("PT87600H").unwrap(), "P3650D");
    }

    #[test]
    fn within_zero_negative_and_unknown_units_are_usage_errors() {
        for bad in [
            "0h",
            "0m",
            "0d",
            "-1h",
            "3x",
            "h",
            "",
            "24",
            "1.5h",
            "P1M",
            "99999999999999999999d",
        ] {
            let err = parse_within(bad).unwrap_err();
            assert!(matches!(err, Fail::Usage(_)), "{bad:?}");
            assert!(err.to_string().contains("--within"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn until_is_normalized_to_seconds_and_utc() {
        assert_eq!(
            parse_until("2026-09-01T17:00Z").unwrap(),
            "2026-09-01T17:00:00Z"
        );
        assert_eq!(
            parse_until("2026-09-01T10:00:00-07:00").unwrap(),
            "2026-09-01T17:00:00Z"
        );
    }

    #[test]
    fn naive_until_is_a_usage_error() {
        let err = parse_until("2026-09-01T17:00:00").unwrap_err();
        assert_eq!(err.code(), 2);
        let message = err.to_string();
        assert!(message.contains("offset"), "{message}");
        assert!(message.contains("2026-09-01T17:00Z"), "{message}");
    }

    #[test]
    fn blank_values_are_refused() {
        assert_eq!(non_blank("   ", "--reason").unwrap_err().code(), 2);
        assert_eq!(non_blank(" kept ", "--reason").unwrap(), "kept");
    }

    #[test]
    fn satisfied_without_evidence_is_malformed() {
        let args = ResolveArgs {
            id: "pnk_4f3a91".into(),
            ts: None,
            satisfied: true,
            cancelled: false,
            released: false,
            lapsed: false,
            refused: false,
            evidence: Vec::new(),
            reason: None,
            note: None,
            by: None,
            meta: None,
        };
        let err = resolution_from(&args).unwrap_err();
        assert_eq!(err.code(), 2);
        assert!(err.to_string().contains("--evidence"), "{err}");
    }

    #[test]
    fn blank_evidence_is_malformed() {
        let args = ResolveArgs {
            id: "pnk_4f3a91".into(),
            ts: None,
            satisfied: true,
            cancelled: false,
            released: false,
            lapsed: false,
            refused: false,
            evidence: vec!["   ".into()],
            reason: None,
            note: None,
            by: None,
            meta: None,
        };
        assert_eq!(resolution_from(&args).unwrap_err().code(), 2);
    }

    #[test]
    fn cancelled_needs_a_reason_and_refuses_evidence() {
        let bare = ResolveArgs {
            id: "pnk_4f3a91".into(),
            ts: None,
            satisfied: false,
            cancelled: true,
            released: false,
            lapsed: false,
            refused: false,
            evidence: Vec::new(),
            reason: None,
            note: None,
            by: None,
            meta: None,
        };
        assert_eq!(resolution_from(&bare).unwrap_err().code(), 2);

        let with_evidence = ResolveArgs {
            evidence: vec!["https://example.org/x".into()],
            reason: Some("upstream schema was withdrawn".into()),
            ..bare
        };
        assert_eq!(resolution_from(&with_evidence).unwrap_err().code(), 2);
    }

    #[test]
    fn released_takes_an_optional_reason() {
        let args = ResolveArgs {
            id: "pnk_4f3a91".into(),
            ts: None,
            satisfied: false,
            cancelled: false,
            released: true,
            lapsed: false,
            refused: false,
            evidence: Vec::new(),
            reason: None,
            note: None,
            by: None,
            meta: None,
        };
        assert!(matches!(
            resolution_from(&args).unwrap(),
            Outcome::Released(None)
        ));
    }

    // ------------------------------------------------------------------ meta

    fn value(json: &str) -> serde_json::Value {
        serde_json::from_str(json).unwrap_or_else(|e| panic!("bad test JSON {json}: {e}"))
    }

    #[test]
    fn meta_that_is_not_an_object_is_malformed_whatever_it_is() {
        for json in ["null", "true", "3", r#""a string""#, r#"[{"by":"x"}]"#] {
            let err = check_meta(&value(json)).unwrap_err();
            assert_eq!(err.code(), 2, "{json}");
            let message = err.to_string();
            assert!(message.contains("§1"), "{json}: {message}");
            assert!(
                message.contains("Nothing was appended"),
                "{json}: {message}"
            );
        }
    }

    #[test]
    fn the_refusal_names_what_arrived_instead_of_an_object() {
        for (json, kind) in [
            ("null", "null"),
            ("true", "a boolean"),
            ("3", "a number"),
            (r#""x""#, "a string"),
            ("[]", "an array"),
        ] {
            let message = check_meta(&value(json)).unwrap_err().to_string();
            assert!(
                message.contains(kind),
                "{json} should be called {kind}: {message}"
            );
        }
    }

    #[test]
    fn an_empty_meta_object_is_malformed_rather_than_stored() {
        // Same rule as `--reason "   "`: offered and left blank is not declined.
        let err = check_meta(&value("{}")).unwrap_err();
        assert_eq!(err.code(), 2);
        assert!(err.to_string().contains("empty object"), "{err}");
    }

    #[test]
    fn meta_is_capped_and_the_message_says_by_how_much() {
        let under = format!(r#"{{"pad":"{}"}}"#, "x".repeat(MAX_META_BYTES - 20));
        let object = check_meta(&value(&under)).expect("just under the cap is fine");
        assert_eq!(object.len(), 1);

        let over = format!(r#"{{"pad":"{}"}}"#, "x".repeat(MAX_META_BYTES));
        let err = check_meta(&value(&over)).unwrap_err();
        assert_eq!(err.code(), 2);
        let message = err.to_string();
        assert!(message.contains(&MAX_META_BYTES.to_string()), "{message}");
        assert!(message.contains("Nothing was appended"), "{message}");
    }

    #[test]
    fn nesting_is_never_a_reason_to_refuse_meta() {
        // Opaque means opaque: pinki checks the shape of the door, not the room.
        let object = check_meta(&value(
            r#"{"a":{"b":{"c":[1,2,{"d":null}]}},"e":false,"f":1.5}"#,
        ))
        .expect("nested meta is fine");
        assert_eq!(object.len(), 3);
    }

    #[test]
    fn a_meta_flag_that_is_not_json_is_a_usage_error() {
        let err = meta_flag(Some("by=offboard")).unwrap_err();
        assert_eq!(err.code(), 2);
        assert!(err.to_string().contains("--meta is not JSON"), "{err}");
        assert!(meta_flag(None).unwrap().is_none());
    }

    #[test]
    fn meta_renders_on_one_line_for_the_human_block() {
        let object = check_meta(&value(r#"{"by":"offboard","attempt":2}"#)).unwrap();
        let line = one_line(&object);
        assert_eq!(line, r#"{"attempt":2,"by":"offboard"}"#);
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn ellipsize_counts_characters_and_stays_ascii() {
        assert_eq!(ellipsize("short", 10), "short");
        assert_eq!(ellipsize("abcdefghijkl", 8), "abcde...");
        // Multi-byte text must not be sliced mid-character.
        assert_eq!(ellipsize("ααααααααα", 5), "αα...");
        assert_eq!(ellipsize("a\tb", 10), "a b");
    }
}
