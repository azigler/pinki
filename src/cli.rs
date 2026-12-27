//! The argument surface — DESIGN.md §5's nine verbs, and nothing else.
//!
//! This module only *describes* the command line. Everything it accepts is then
//! validated by [`crate::verbs`], because several of §5's rules are ours to state in
//! our own words: an `--evidence` list that is empty or blank (§4: "A resolve event
//! with an empty `evidence` list is malformed, and pinki says so"), an `--until` that
//! is not an instant, and the stdin form of `promise`. Rules that clap can express
//! without editorializing — mutual exclusion, requiredness of a positional — live
//! here.

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};

/// pinki — a tiny promise broker: an append-only log of obligations between named
/// agents.
#[derive(Debug, Parser)]
#[command(
    name = "pinki",
    version,
    about = "A tiny promise broker: an append-only log of obligations between named agents.",
    long_about = "pinki records who owes what to whom, by when — and computes state from an \
append-only log rather than storing it. It makes no network calls: the ledger is a file at \
$PINKI_LEDGER (default ./.pinki/ledger.jsonl), and every verb reads and writes JSON."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Speak a promise into existence. With no TEXT, reads one record as JSON on stdin.
    Promise(PromiseArgs),
    /// Move a promise's deadline. The debtor's own act; every prior horizon is kept.
    Amend(AmendArgs),
    /// End a promise with one of five attributed outcomes.
    Resolve(ResolveArgs),
    /// Relabel the outcome of the winning resolution; keep its original log line.
    Correct(CorrectArgs),
    /// Publish an assessment of a promise. Never terminal — the promise stays as open as it was.
    Assess(AssessArgs),
    /// List promises, filtered by computed state.
    Ls(LsArgs),
    /// Show one promise: its record, its state, its resolution, and every assessment.
    Show(ShowArgs),
    /// Emit a versioned, read-only view of promises for visualizers.
    Export(ExportArgs),
    /// Emit an A2A block to stdout. Calls nothing.
    A2a {
        #[command(subcommand)]
        command: A2aCommand,
    },
}

#[derive(Debug, Args)]
pub struct PromiseArgs {
    /// The thing owed, as free text. Omit it to read a full record as JSON on stdin.
    pub text: Option<String>,

    /// Event timestamp for importing history; defaults to the current second.
    #[arg(long, value_name = "ISO")]
    pub ts: Option<String>,

    /// The debtor — who owes. An A2A AgentCard identity.
    #[arg(long, value_name = "WHO")]
    pub by: Option<String>,

    /// The creditor — who is owed.
    #[arg(long, value_name = "WHO")]
    pub to: Option<String>,

    /// Deadline, as an ISO-8601 instant with an offset (e.g. 2026-09-01T17:00Z).
    #[arg(long, value_name = "ISO")]
    pub until: Option<String>,

    /// Antecedent: the id of the promise this one waits on.
    #[arg(long, value_name = "ID")]
    pub on: Option<String>,

    /// With --on: how long after the antecedent is satisfied this is due, as <int>m,
    /// <int>h, <int>d or an ISO-8601 duration (24h, PT24H). --until stays the outer
    /// bound: the horizon is the earlier of --until and satisfaction + this.
    #[arg(long, value_name = "DURATION")]
    pub within: Option<String>,

    /// The A2A Task.id this promise is about, when there is one.
    #[arg(long, value_name = "ID")]
    pub task: Option<String>,

    /// Use this id instead of minting one. Any non-blank string with no whitespace, no
    /// control characters and no invisible characters, up to 128 characters — bring
    /// your own id space. The `pnk_` prefix is reserved for ids pinki mints.
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Opaque provenance, as a JSON object. pinki stores it and never reads it.
    #[arg(long, value_name = "JSON")]
    pub meta: Option<String>,
}

#[derive(Debug, Args)]
pub struct AmendArgs {
    /// The promise whose deadline is moving.
    pub id: String,

    /// Event timestamp for importing history; defaults to the current second.
    #[arg(long, value_name = "ISO")]
    pub ts: Option<String>,

    /// The new deadline, as an ISO-8601 instant with an offset (e.g. 2026-09-01T17:30Z).
    /// It may be earlier than the current one: deadlines move both ways.
    #[arg(long, required = true, value_name = "ISO")]
    pub until: String,

    /// Why the deadline moved. Encouraged, not required.
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,

    /// Skip the still-wanted and reason warnings for this call. Only moves to
    /// a later recorded --until count or warn. Automated extensions still count.
    /// PINKI_AMEND_ASK_AT sets the first extension that warns
    /// (unset or empty: 3; 0: disabled). Non-empty values
    /// must be ASCII digits fitting u64; leading zeros are allowed, signs and
    /// whitespace are not.
    #[arg(long)]
    pub automated: bool,

    /// Who is moving it. Defaults to the debtor, and §8.2 admits nobody else — an
    /// observer's view of a deadline is an `assess`, not an amend.
    #[arg(long, value_name = "WHO")]
    pub by: Option<String>,

    /// Opaque provenance for this amendment, as a JSON object. Never read.
    #[arg(long, value_name = "JSON")]
    pub meta: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("outcome")
        .required(true)
        .multiple(false)
        .args(["satisfied", "cancelled", "released", "lapsed", "refused"])
))]
pub struct ResolveArgs {
    /// The promise being resolved.
    pub id: String,

    /// Event timestamp for importing history; defaults to the current second.
    #[arg(long, value_name = "ISO")]
    pub ts: Option<String>,

    /// Resolved by the debtor, with evidence. Requires --evidence.
    #[arg(long)]
    pub satisfied: bool,

    /// Resolved by the debtor, with a reason. Requires --reason.
    #[arg(long)]
    pub cancelled: bool,

    /// The creditor lets the debtor off. A reason is encouraged, not required.
    #[arg(long)]
    pub released: bool,

    /// The horizon passed and the work can no longer be done. Requires --by.
    #[arg(long)]
    pub lapsed: bool,

    /// The debtor says the work will not be done. Requires --reason and --by.
    #[arg(long)]
    pub refused: bool,

    /// A reference pointing outward at something another party could go and look at.
    /// Repeatable. Required with --satisfied.
    #[arg(long, value_name = "REF")]
    pub evidence: Vec<String>,

    /// Why. Required with --cancelled and --refused; optional with --released and --lapsed.
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,

    /// Free text about the resolution. Shown by `show`; never counts as evidence.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,

    /// Who is claiming this. Required for --lapsed and --refused.
    #[arg(long, value_name = "WHO")]
    pub by: Option<String>,

    /// Opaque provenance for this resolve, as a JSON object. Never read.
    #[arg(long, value_name = "JSON")]
    pub meta: Option<String>,
}

#[derive(Debug, Args)]
pub struct CorrectArgs {
    /// The resolved promise whose outcome was recorded incorrectly.
    pub id: String,

    /// The corrected outcome.
    #[arg(long = "as", value_name = "STATE", value_parser = ["satisfied", "cancelled", "released", "lapsed", "refused"])]
    pub outcome: String,

    /// A reference to completed work. Required for --as satisfied; repeatable.
    #[arg(long, value_name = "REF")]
    pub evidence: Vec<String>,

    /// Why the earlier outcome was wrong.
    #[arg(long, value_name = "TEXT")]
    pub reason: String,

    /// The author of the winning resolution. Only that author may correct it.
    #[arg(long, value_name = "WHO")]
    pub by: String,

    /// Event timestamp for importing history; defaults to the current second.
    #[arg(long, value_name = "ISO")]
    pub ts: Option<String>,

    /// Opaque provenance for this correction, as a JSON object. Never read.
    #[arg(long, value_name = "JSON")]
    pub meta: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("judgment")
        .required(true)
        .multiple(false)
        .args(["violated", "retracted"])
))]
pub struct AssessArgs {
    /// The promise being assessed.
    pub id: String,

    /// Event timestamp for importing history; defaults to the current second.
    #[arg(long, value_name = "ISO")]
    pub ts: Option<String>,

    /// Assert that this promise was broken. A judgment, attributed to --observer.
    #[arg(long)]
    pub violated: bool,

    /// Withdraw one of your own earlier assessments. Requires --supersedes.
    #[arg(long)]
    pub retracted: bool,

    /// Who is making the assessment.
    #[arg(long, required = true, value_name = "WHO")]
    pub observer: String,

    /// Free text supporting the assessment.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<String>,

    /// Replace an earlier assessment of this promise by the SAME --observer, named by
    /// its `ts` as `show` prints it. The earlier line stays in the log, marked superseded.
    #[arg(long, value_name = "TS")]
    pub supersedes: Option<String>,

    /// Opaque provenance for this assessment, as a JSON object. Never read.
    #[arg(long, value_name = "JSON")]
    pub meta: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("scope")
        .multiple(false)
        .args(["open", "overdue", "all", "state"])
))]
pub struct LsArgs {
    /// Everything not in a terminal state: conditional + detached + overdue. The default.
    #[arg(long)]
    pub open: bool,

    /// The overdue subset alone.
    #[arg(long)]
    pub overdue: bool,

    /// Every promise, terminal states included.
    #[arg(long)]
    pub all: bool,

    /// One computed state, including terminal outcomes.
    #[arg(long, value_name = "STATE", value_parser = ["conditional", "detached", "overdue", "satisfied", "cancelled", "released", "lapsed", "refused", "expired"])]
    pub state: Option<String>,

    /// Only promises owed BY this identity.
    #[arg(long, value_name = "WHO")]
    pub by: Option<String>,

    /// Only promises owed TO this identity.
    #[arg(long, value_name = "WHO")]
    pub to: Option<String>,

    /// Show the `on` graph as a forest; JSON nests children under antecedents.
    #[arg(long)]
    pub tree: bool,

    /// Emit a JSON array instead of a table.
    #[arg(long)]
    pub json: bool,
}

impl LsArgs {
    /// Which computed states to show. `--open` when nothing is asked for: §5's `ls`
    /// is a working list, and a terminal promise is not work.
    pub fn scope(&self) -> Scope {
        if let Some(state) = &self.state {
            Scope::State(state.clone())
        } else if self.all {
            Scope::All
        } else if self.overdue {
            Scope::Overdue
        } else {
            Scope::Open
        }
    }
}

/// The state filter `ls` applies — §5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// conditional + detached + overdue.
    Open,
    /// overdue alone.
    Overdue,
    /// Everything, terminal states included.
    All,
    /// One named computed state.
    State(String),
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The promise to show.
    pub id: String,

    /// Show every promise transitively waiting on this one.
    #[arg(long)]
    pub waiters: bool,

    /// Emit one JSON object instead of a human-readable block.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ExportFormat {
    Json,
    Jsonl,
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// One document (json) or one promise per line (jsonl). Defaults to json.
    #[arg(long, value_enum, default_value_t = ExportFormat::Json)]
    pub format: ExportFormat,

    /// Include only these computed states. Repeat to include more than one.
    #[arg(long, value_name = "STATE", value_parser = ["conditional", "detached", "overdue", "satisfied", "cancelled", "released", "lapsed", "refused", "expired"])]
    pub state: Vec<String>,

    /// Include only promises owed by this identity.
    #[arg(long, value_name = "URI")]
    pub debtor: Option<String>,

    /// Include only promises owed to this identity.
    #[arg(long, value_name = "URI")]
    pub creditor: Option<String>,

    /// Include promises declared at or after this ISO-8601 instant.
    #[arg(long, value_name = "ISO")]
    pub since: Option<String>,

    /// Compute overdue against this ISO-8601 instant. Defaults to the current time.
    #[arg(long, value_name = "ISO")]
    pub now: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum A2aCommand {
    /// Emit the AgentCard extension block.
    Card {
        /// Extension version. v0 is available for one minor release.
        #[arg(long, value_enum, default_value_t = A2aExt::V1)]
        ext: A2aExt,
    },
    /// Emit one Task metadata block carrying the requested promises.
    Task {
        /// Promise ids, carried in this order.
        #[arg(required = true, num_args = 1..)]
        ids: Vec<String>,
        /// Node that publishes the promises. Defaults to PINKI_NODE, then the short hostname.
        #[arg(long, value_name = "HOST")]
        node: Option<String>,
        /// Seat that owns the promises. Required for v1.
        #[arg(long, value_name = "SEAT")]
        seat: Option<String>,
        /// Extension version. v0 is available for one minor release.
        #[arg(long, value_enum, default_value_t = A2aExt::V1)]
        ext: A2aExt,
        /// Compute state as of this ISO-8601 instant. Defaults to the current second.
        #[arg(long, value_name = "ISO")]
        now: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum A2aExt {
    V0,
    V1,
}
