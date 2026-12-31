# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Minor versions carry the work as it lands. **1.0.0 is reserved for done** — for the
point where the vocabulary and the A2A binding are stable enough that other people's
tools can depend on them, not merely read them.

## [Unreleased]

### Changed

- Writers refuse a device or a pipe as the ledger on Unix.
- `pinki ls` can list open promises faster. Writers keep a disposable
  `<ledger>.open` beside the ledger. Reads check the
  entire ledger and fall back to it if the copy is missing or stale.

### Fixed

- A torn final event no longer blocks the ledger. pinki warns with the file
  and line number, preserves the fragment and marks it on the next append.
  Other malformed lines still fail. Older builds cannot read marked fragments.
- All five writers lock the ledger before checking it. Concurrent declarations
  and resolutions now get the same refusals as sequential ones. Writers time
  out after 30 seconds with exit 1. They release the lock before printing.
  On Unix, they reopen a ledger replaced while they waited. Readers take no lock.

## [0.7.0] - 2026-12-29

Deadlines can now depend on another promise. `--within` says "one day after that is done",
which is better than a guessed time when your work starts at someone else's finish. For
example, a tester who waits for a free machine can promise a result within 90 minutes of
the moment the machine is free. Reads also say more: whether a promise was kept on time,
who waits on it, and whether its record changed since you last read it.

Ledgers from v0.6.0 need no change. One call breaks: `a2a task --ext v0` refuses `--node`
and `--seat`.

### Added

- `pinki promise --on ID --within DURATION` gives a dependent promise a horizon
  relative to its antecedent. `DURATION` is `<int>s|m|h|d|w` or an ISO-8601
  duration; pinki parses it to whole seconds and stores one canonical form after
  `until` (`P<n>D`, else `PT<n>H`, `PT<n>M`, `PT<n>S`; `"within":"P1D"`), and the key
  is absent when not given. Fractions, commas, months, years, zero, negative and
  anything over 3650 days exit 2 without appending. `--until` stays required as the
  outer bound. On stdin, put `within` in the record. While the antecedent is open,
  an unresolved dependent stays `conditional`. Once the antecedent is satisfied,
  `overdue`, `on_time` and `lapsed` use `min(until, t0 + within)`. `t0` is
  the later of the antecedent's satisfaction (`resolve` or `correct`) and the
  dependent's own declaration. `show` (text and `--json`), `export`, `ls --json` rows
  and both `a2a` blocks carry the computed `effective_until` once known; `ls` text and
  `ls --tree` print `(effective <instant>)` after the `until`. `within` without `on`
  exits 2 without appending. `amend` moves only `until`. It warns, even with
  `--automated`, when a later `until` leaves the deadline at `t0 + within`.
  This feature alone leaves reads of ledgers without `within` byte-for-byte
  unchanged. 0.6.0 ignores `within` and sees only the outer bound. It can show
  `detached` where this build shows `overdue`.

- On the third and each later extension, `amend` asks whether a promise is still
  wanted and warns when `--reason` is absent. Only moves to a later recorded
  `until` count or trigger these warnings, even with `--within`.
  Both stderr lines start with `pinki: warning:` and
  print only after the append succeeds. `PINKI_AMEND_ASK_AT` sets the threshold
  (unset or empty means `3`; `0` disables it; otherwise ASCII digits fitting
  `u64`, with leading zeros allowed and no signs or whitespace), and `--automated`
  skips the lines for one call. Automated extensions still count. An invalid
  threshold exits 2 without appending, even with `--automated`.

- `show` and both export formats list direct `dependents`, including resolved
  promises, with id, debtor and state, excluding self-links. Horizon moves after
  a dependent's declaration carry `moved_after_dependents: true`; equal instants
  use log order. Unreadable instants omit the fact without failing reads. Human
  `show` marks those moves in its horizon history (#36). No notifications are sent.

- Satisfied promises carry `on_time` in `show --json` and both export formats.
  The fact compares the winning resolve timestamp with `effective_until` when
  present, otherwise the current `until`. Corrections keep that timestamp.
  Human `show` and `ls` mark satisfaction as on time or late. An unreadable
  instant leaves the label plain and `on_time` absent.
  The JSON export summary splits satisfied promises into `satisfied_on_time`,
  `satisfied_late` and `satisfied_unknown`. It omits all three when none are
  satisfied (#34). `ls --json` and both A2A Task versions omit `on_time`,
  `dependents` and `moved_after_dependents`.

- A2A v1 records carry `provenance.record_ref` beside `ledger_ref`:
  `HOST:sha256:<digest>` over only that promise's own ledger lines (its
  declaration, amends, resolution, corrections and assessments, plus the
  declaration, resolution and corrections of its `on` antecedents). It does not
  change on writes to unrelated promises. Time alone can still make a promise
  `overdue`. v1 keeps its URI and the same rule for `ledger_ref`.
  A2A-EXTENSION.md defines the rule and how to compare.

### Changed

- **Breaking change for scripts.** `a2a task --ext v0` now exits 2 if passed
  `--node` or `--seat`. Remove both flags from v0 calls.

### Fixed

- An append to a ledger whose last line has no newline keeps both events readable.
  Before, the two events ran together and no verb could read the ledger again.
- A saved `amend` exits 0 also when its warnings cannot be written to stderr.

### Deprecated

- A2A v0 stays in v0.7.0. It is deprecated and will be removed in a later minor
  release. The changelog of the preceding release will announce the removal.

### Documentation

- Explain how to reproduce `record_ref` and when a cached promise can turn
  `overdue`. Document possible precision loss for numbers in `meta`.
- Explain the two-party reading of refusal: the debtor's refusal stays terminal,
  and the creditor can publish its own assessment. Record why a non-terminal
  `decline` verb was not adopted (#33).
- Document recurring work as separate promises linked with `--on`, with a runnable
  README example. Recurring or renewing promises remain out of scope.

## [0.6.0] - 2026-11-08

### Added

- A2A promise extension v1 is the default for `a2a card` and `a2a task`.
  `a2a task --seat SEAT [--node HOST] ID [ID ...]` emits one ordered promise
  list under the v1 `/promises` metadata key. Each record adds `node`,
  `qid` (`HOST:SEAT:ID`), and a node-prefixed ledger reference. The node
  defaults to `PINKI_NODE`, then the short host name. `--ext v0` keeps the
  original card and single-promise task output for one minor release; v0 is
  deprecated and will be removed in the next minor release.

### Fixed

- The README's install lines now name v0.6.0.
- A2A-EXTENSION.md states the trust-boundary rule for `ledger_ref` and `as_of` directly.
- `scripts/check-readme.sh` now builds the tree it checks (`cargo build --release --locked`) unless
  `PINKI_BIN` is set. A leftover `target/release` build or an older installed `pinki` can no
  longer make the check fail, or pass, falsely.

## [0.5.0] - 2026-10-18

### Added

- **`correct` relabels a mislabelled outcome** (append-only). `pinki correct ID --as
  satisfied|cancelled|released|lapsed|refused --reason TEXT --by WHO` (plus `--evidence`
  for `satisfied`) records a correction of the winning `resolve`. The first resolve still
  wins as the resolution record and stays in the ledger; the latest authorized correction
  in log order sets computed state, including dependents. Only the author of the winning
  resolution may correct it (the same-author rule as assessment supersede). `show` and
  `export` include the correction history. A correction that repeats the current state is
  a named no-op (DESIGN.md §4).
- **`a2a task` carries provenance.** The metadata block adds
  `provenance: {as_of, ledger_ref}`: the UTC instant the computed state is true as of, and
  an opaque `sha256:` reference to the ledger snapshot it was read from (never a local
  path). `--now ISO` fixes `as_of` for reproducible output (A2A-EXTENSION.md §1).

- `resolve --lapsed --by WHO` records a deadline that passed when the work can
  no longer be done; `resolve --refused --reason TEXT --by WHO` records the
  debtor's refusal. Both are terminal states in reads, export, and A2A task.
  `correct --as` accepts both outcomes; old ledger exports keep their bytes.

- `resolve --note TEXT` stores a prose note on the resolve event. `show` displays
  it in text and JSON. It never counts as evidence for satisfaction (#8).
- `a2a task` adds the `show --json` read model under its existing extension key:
  computed promise state, resolution with evidence, and attributed assessments.
  The declaration stays at the same path (#7).
- DESIGN.md §4 gives cursor and writer rules for building ledger readers (#3).

- `promise`, `resolve`, `assess`, and `amend` accept `--ts ISO`; a stdin promise
  record may carry `ts`. New events label timestamp `source` as `supplied` or
  `cli`. Supplied timestamps may be past but at most 300 seconds ahead of the
  current clock. `show --json` and `ls --json` now expose declaration `ts` and
  event sources; text `show` marks supplied timestamps. Older rows keep source
  absent. Assessment timestamp uniqueness also applies to supplied times.
- **Graph reads for the existing `on` edge**
  ([#10](https://github.com/azigler/pinki/issues/10)). `ls --tree` indents
  dependents under their antecedent; `--json` nests them in `children`. Every
  row carries the fold's computed state. `show ID --waiters` lists direct and
  transitive dependents, with `depth` in its flat JSON output. A promise with
  an unknown antecedent appears as a marked root. These are read views only;
  the ledger format and `export` are unchanged.
- **`export` includes assessment history for viewers.** Version 1 JSON and JSONL
  add `supersedes` and `superseded_by` when an assessment names or is replaced by
  another line, and `after_resolution: true` for an assessment appended after the
  winning resolution. Absent fields mean no relation or a pre-resolution assessment.
  Existing export fields and the version number are unchanged.
- **An observer can supersede its own assessment**
  ([#1](https://github.com/azigler/pinki/issues/1)). `assess` takes
  `--supersedes TS`, the `ts` of an earlier assessment of the same promise, as `show`
  prints it. Pair it with `--violated` to correct the judgment, or with the new
  `--retracted` to withdraw it. **Same author only**: the reference is read together with
  `--observer`, and a `ts` that names another observer's assessment is refused (exit 1)
  with the rule cited. The fold applies the same rule, so a hand-written line cannot get
  round it. The earlier line stays in the ledger unchanged. The new line carries
  `"supersedes":"<ts>"`, and `show` lists both: `superseded_by` (the replacing line's
  `ts`, or `null`) and `supersedes` in `--json`, and a `superseded by` / `replaces` line
  under each in text. A reference that matches nothing, matches two of your lines, or
  names a line that is already superseded is refused, and nothing is appended. A second
  assessment by the same observer of the same promise in one second is also refused;
  retry in a second so each assessment can be named uniquely.
- **`show` marks an assessment made after the resolution**
  ([#4](https://github.com/azigler/pinki/issues/4)). `--json` carries
  `"after_resolution": true|false` on every assessment. Once a promise is resolved, the
  text block now prints `made before resolution` or `made after resolution` under
  each assessment of a resolved promise.
  The assessment is still accepted (exit 0): a dispute after the fact is a real speech
  act (DESIGN.md §3). "After" is log order, like an amend's "latest".

Older readers still read these ledgers. They ignore `supersedes` and show a retraction
as an assessment whose `state` is `retracted`, beside the line it withdraws.

### Changed

- Rewrote the README for agents. `scripts/check-readme.sh` runs every README shell
  example in order against a fresh ledger.

## [0.4.0] - 2026-10-11

A missing ledger is no longer an empty one. This is a minor release, not a patch, because a
caller can see the change: `ls`, `show`, `export` and `a2a task` now exit 1 on a ledger file
that does not exist, where they exited 0 with empty output. A tool that reads a ledger before
its first write, and counted on `[]`, has to handle that exit. Ledgers are unchanged: v0.3.0
and v0.4.0 read the same files.

### Fixed

- **A read from the wrong directory no longer says you owe nothing**
  ([#15](https://github.com/azigler/pinki/issues/15)). With `PINKI_LEDGER` unset the
  ledger is `./.pinki/ledger.jsonl`, relative to the working directory, and a missing
  file was read as an empty ledger — so `pinki ls` run from anywhere else printed
  `the ledger at ./.pinki/ledger.jsonl holds no promises` and exited 0. The verbs that
  only read — `ls`, `show`, `export` and `a2a task` — now exit 1 when the ledger file
  does not exist, print nothing on stdout (`ls --json` no longer prints `[]` for it),
  and name the absolute path they looked at and why: `PINKI_LEDGER` is unset and the
  default was used, or `PINKI_LEDGER` names a file that does not exist. A read never
  creates the file. The writing verbs are unchanged: the first `promise` still creates
  the ledger, and `amend`, `resolve` and `assess` still read a missing file as empty
  before they refuse an undeclared id.
- **The empty-ledger note names the ledger absolutely**: `the ledger at
  /abs/path/.pinki/ledger.jsonl holds no promises`. A ledger file that exists and holds
  nothing is still an empty ledger to every verb, exit 0, exactly as before.

## [0.3.0] - 2026-09-28

A read side for the ledger. Until now the only ways to see the promise graph were `ls`
and `show`, both written for a person at a terminal. `export` writes it for tools: one
versioned document a visualizer can draw from, carrying what the fold computes and
leaving every judgment attributed to the observer who made it.

### Added

- **`pinki export`** — a versioned, read-only JSON view of every promise for
  visualizers, or one promise per line with `--format jsonl`. It carries the current
  and original deadlines, amendments, resolution, assessments and their provenance.
  Filters select computed state, debtor, creditor and declaration time; `--now`
  fixes the overdue boundary for reproducible output. The export reports what the
  fold knows and leaves judgments attributed to their observers.

## [0.2.0] - 2026-09-13

The first release shaped by adoption. Three issues filed by a fleet trying to run its
promises through the released binary, each fixed and merged as its own PR: a deadline
that moves without moving silently ([#9](https://github.com/azigler/pinki/issues/9)),
an id you already have ([#5](https://github.com/azigler/pinki/issues/5)), and
provenance that survives the seam ([#6](https://github.com/azigler/pinki/issues/6)).
Every compatibility statement below was measured against the installed v0.1.0 binary
rather than inferred from the schema — and the three answers differ, which is the
reason to measure. Until this release both binaries answered `pinki 0.1.0` to
`--version`; now the version number tells them apart, which is what makes those
statements checkable by anyone holding a binary.

### Added

- **The `amend` event, and the `amend` verb** — a deadline that moves, without a
  silent move and without a phantom record per move. `pinki amend <ID> --until ISO
  [--reason TEXT] [--by WHO]` appends `{"type":"amend","promise":…,"by":…,"until":…}`
  beside the declaration; the fold takes the latest amend's `until` as the current
  horizon and keeps every earlier one, which `show` lists in order (text and
  `--json`'s `horizons`). `ls`, `show` and the A2A `metadata` block all carry the
  horizon as it stands, so an outside observer computes the same `overdue` as the
  fleet that owns the promise. Closes
  [#9](https://github.com/azigler/pinki/issues/9), which arrived with the
  measurement that motivates it: an escalation ladder re-declaring the same id had an
  observer scoring a live promise overdue 32 minutes before its owner did.
- **DESIGN.md § 8's second open question is settled** — the `amend` event, not
  re-declaration and not supersede-with-lineage, with the reasoning and the rejected
  alternatives recorded in place (§ 4 and § 8.2).
- **Forward tolerance for event types.** An event whose `type` this build does not know
  is now read, warned about on stderr with its line number, and ignored by the fold,
  instead of aborting the whole ledger. One unknown line no longer costs you the file.
  A line that is not an event at all is still fatal — "an event I have not heard of" and
  "not an event" are different things, and only the first is survivable.

- **`meta`: one reserved, opaque object on the record — the provenance extension
  point** ([#6](https://github.com/azigler/pinki/issues/6)). The record was a closed
  set of seven keys, and `pinki promise` reads stdin with `deny_unknown_fields`, so an
  existing obligation row could not be piped in without first projecting away
  everything it carried about *provenance* — which component declared it, on whose
  behalf, under which policy. `meta` is where that goes: an optional JSON object,
  stored verbatim, handed back by `show`, `ls --json` and `a2a task`, and **never
  interpreted**. Accepted on stdin (`{"promise":…,"meta":{…}}`) and as
  `--meta '<json object>'`.

  The arithmetic fields stay closed, and that is the point of the shape: state is a
  fold over `on`, `until` and the resolve events, so a field the fold consults is a
  field two implementations can disagree about. The fold cannot see `meta` at all —
  tested by mutating `meta` on every event in a ledger and asserting that every
  computed state is identical.

- **`meta` on `resolve` and `assess` too**, under the same opaque rule, via `--meta`.
  An adopting system's resolve rows carry their own provenance — which component
  resolved this, on whose behalf, citing what — and that belongs to the act, not to
  the promise, so it rides the event that performed it. `show --json` returns it under
  `resolution.meta` and each `assessments[].meta`.

- **`meta` on `amend` too**, by the same rule and through the same `--meta` flag:
  `pinki amend <ID> --until ISO [--meta '<json object>']` writes it last on the amend
  line, and `show` hands it back under the horizon it belongs to — `horizons[].meta`
  in `--json`, one line beneath that horizon in the text block. An escalation ladder is
  the thing that writes most amends and exactly the writer with provenance to carry
  (which rung, which attempt, under which policy); shipping `amend` as the one
  meta-less event would have made a ladder project away the half of its row that says
  who was nudging. The declaration's own horizon carries no `meta` — a promise's
  provenance is the record's, already handed back with the record. Compatibility is
  unchanged from what the `amend` event itself already states: a ledger with an amend
  line in it needs this version or later, whether or not that line carries `meta`.

- Three shape rules at the edge, each exit 2 with nothing appended: `meta` must be an
  object (a consumer has to be able to read the one key it knows and ignore the rest),
  may not be empty (`{}` is provenance offered and left blank — omit it and no key is
  written at all), and is capped at 8 KiB, measured on its canonicalized, compact
  serialized form after parsing — not on the literal `--meta` input bytes, so a caller
  byte-budgeting input should expect whitespace stripped and keys sorted before the
  measurement (a ledger line is a line). Nothing *inside* it is checked: nesting,
  arrays, nulls and unknown keys are all fine, because opaque means opaque. On the
  stdin form of `promise`, a `--meta` flag is refused rather than silently ignored.
  Duplicate keys inside `meta` resolve last-wins on parse (`serde_json`'s documented
  behavior), silently.

### Changed

- **The deadline in `ls`, `show` and `a2a task` is the current one**, not the
  declared one, once a promise has been amended. The declaration itself is never
  rewritten: `first declaration wins` is unchanged, and a fold that skips `amend`
  events still answers what it answered before — the declared horizon.

- **`--id` accepts an id you already have.** It used to refuse anything that was not
  `pnk_` plus six lowercase hex digits, which made the one affordance that looks like
  "carry your ledger over" not be one. A supplied id is now opaque: any non-blank
  string with no whitespace, no control characters and no invisible characters, up to
  128 characters. Minting
  is untouched — leave `--id` off and you get a `pnk_` id exactly as before — and the
  stdin record's `"id"` takes the same forms, by the same code. Closes
  [#5](https://github.com/azigler/pinki/issues/5).

  Two consequences, both from the issue. **Adoption**: an arriving ledger keeps the
  ids other systems already reference, instead of needing a permanent side table
  mapping them to pinki's. **The join**: DESIGN.md § 7 offers the ledger join as
  pinki's answer to commitment misalignment, and it is keyed by promise id — so it
  now works between parties who did not both mint here, which is the only version of
  it that was ever worth much.

  What did **not** change, on purpose: there is no `external_id` field. Two id fields
  is two ways to name one promise and a decision, per reader, about which one the `on`
  edge and the A2A `metadata` block key on. One opaque field is the smaller thing that
  works. And uniqueness is unchanged and non-negotiable — declaring an id the ledger
  already declares is refused with § 4's first-declaration-wins message whether it was
  minted or supplied, which is the collision check the six-hex space never really had.

- **An id may not contain an invisible character.** A supplied id holding a character
  with the Unicode **`Default_Ignorable_Code_Point`** property — zero-width spaces and
  joiners, the bidi controls, variation selectors, tag characters, soft hyphen, the
  Hangul fillers — is refused (exit 2, nothing appended, message citing § 1 and naming
  the code point, which is the only way to see a character that renders as nothing).

  It is its own rule because neither of the other two catches it: U+200B ZERO WIDTH
  SPACE is `White_Space=No` in Unicode despite its name, and none of these are control
  characters, so `char::is_whitespace()` and `char::is_control()` are both `false`.
  Without the rule, two ids that are **not equal** can be **indistinguishable** — in
  `pinki ls`, in a terminal, in a code review, and to whoever is deciding whether § 7's
  join matched. An identifier whose equality the eye cannot check is not a handle.

  Non-ASCII is otherwise entirely fine, and tested: `υπόσχεση-91` and `約束-91` are
  accepted. This is a rule about invisibility, not about script. The set is Unicode
  16.0.0's (`DerivedCoreProperties.txt`), carried as a 17-range table in `src/id.rs`
  rather than a new dependency — Cargo.toml's list is DESIGN.md § 7's no-network
  invariant, so a crate has to earn itself, and this one would buy seventeen lines.

- **`pnk_` is reserved for minted ids.** A supplied id wearing that prefix without
  being six lowercase hex digits is refused (exit 2, nothing appended). The
  reservation keeps "was this minted here?" answerable from the id alone, which is
  what lets an unknown-id error distinguish a typo — `pnk_bogus` could never have
  been declared — from a plain lookup miss. An adopter gives up nothing: an id space
  that already starts with `pnk_` is pinki's own.

- **The unknown-id hint no longer calls a foreign id malformed.** `pinki show bogus`
  used to add "(and `bogus` is not even a well-formed pinki id)". Since § 1 now admits
  a caller's own id, that sentence is false — `bogus` is a perfectly declarable id —
  so the hint fires only for the reserved-prefix case above.

### Compatibility

- **A ledger containing an `amend` line requires this version or later. v0.1.0 refuses
  it — the whole file, not the line.** Measured, not assumed:

  ```console
  $ pinki --version
  pinki 0.1.0
  $ PINKI_LEDGER=./with-amends.jsonl pinki ls --all
  pinki: ledger ./with-amends.jsonl: line 2 is not a valid pinki event: unknown
  variant `amend`, expected one of `promise`, `resolve`, `assess`
  $ echo $?
  1
  ```

  Its parser has no fallback for an unknown `type`, and a line that will not parse is
  fatal to the read. So this is **breaking for old readers**, though not for the record
  shape: the `promise` event is byte-identical to what v0.1.0 wrote, and an old reader
  handed a ledger with no amends in it is unaffected. The forward-tolerance above is
  the fix going forward, and it can only ever help the *next* event type — it cannot
  reach backwards into a binary already installed.

- **This one is not breaking, and that is a measured claim rather than a hope.** A
  ledger containing foreign ids is read by **v0.1.0** — the whole file, every verb —
  because nothing about the record's *shape* changed: the `promise` event carries the
  same keys in the same order, and v0.1.0's `--id` refusal was a check on **input**,
  never on what it reads back. Observed against the v0.1.0 binary, on a ledger this
  build wrote:

  ```console
  $ pinki --version
  pinki 0.1.0
  $ PINKI_LEDGER=./foreign.jsonl pinki ls --all
  pr-20260906203134-225e24cd  satisfied  2099-01-01T00:00:00Z  reviewer -> author   hand back a reviewed schema
  pnk_cfb64b                  detached   2099-01-02T00:00:00Z  author -> publisher  ship it
  $ echo $?
  0
  ```

  `show`, `ls --json` and `a2a task` on the foreign id all succeed on v0.1.0 too, and
  so do `resolve` and `assess` against it — those verbs never validated an id's shape,
  they only looked it up. The single thing v0.1.0 cannot do with a foreign id is
  **declare** one: `pinki promise --id pr-20260906203134-225e24cd` still exits 2
  there, which is issue #5 itself.

  So the upgrade is one-directional in exactly one place: a ledger with foreign ids in
  it can be read by an old reader and *appended to* by an old reader; it just cannot
  have had that first line written by one.

- **The invisible-character rule is a check on input too, and worth saying plainly.**
  It refuses a *declaration*; it does not retro-validate a ledger. A row whose id
  already holds an invisible character — written by another implementation, by a hand
  edit, or by an earlier build of this branch — is still read, shown, resolved and
  assessed by **this** version, because no read path re-checks an id's shape. An old
  reader reads it too, for the same reason it reads any other foreign id. The
  asymmetry is therefore the same one as above and no bigger: an id this version will
  not let you declare is an id both old and new readers will still show you. It is
  your ledger; nothing here rewrites or hides a line you already have.

**A ledger containing `meta` is readable by v0.1.0, and v0.1.0 will silently drop the
`meta` from everything it prints.** Measured against the installed v0.1.0 binary on a
meta-bearing ledger written by this version, rather than assumed:

- `ls --all`, `ls --all --json`, `show`, `show --json` and `a2a task` all exit **0**
  and report the correct states — and every one of them omits `meta`. The record's
  `meta`, the resolve's and the assess's are simply not in the output. A v0.1.0 reader
  cannot tell that any provenance was there.
- Nothing is lost from the **file**. v0.1.0 appends to a meta-bearing ledger normally
  (`resolve … --released` → rc 0), and the `meta` on the lines it did not write is
  untouched afterwards; this version still reads it back in full.
- v0.1.0 cannot *write* one, which is issue #6 itself: a stdin record carrying `meta`
  is refused, rc 2, and it has no `--meta` flag either (`error: unexpected argument
  '--meta' found`, rc 2). The stdin refusal, verbatim:

  ```
  unknown field `meta`, expected one of `id`, `promise`, `by`, `to`, `on`, `until`, `task`
  ```

So the honest statement is narrower than "old readers are fine" and narrower than
"old readers break": **a ledger with `meta` needs this version or later to be read
without silent loss.** Provenance is the whole reason the field exists, and a reader
that drops it exits 0 while telling you less than the file says.

One more limit, because "verbatim" should mean what it says: `meta` is stored as a
JSON object and re-emitted with its keys **sorted**, so key order is canonicalised on
the first write. Values, types and nesting round-trip exactly, and every read surface
agrees byte for byte with the ledger line — but if you are diffing bytes against your
own input, diff against the first write instead.

### Refused, on purpose

- **Only the debtor may amend** (§ 8.2). An amend naming anyone else is refused with
  the rule cited and nothing appended; an observer who thinks a deadline should move
  is making an assessment, which is a different speech act with its own verb. Like
  every other rule here this is enforced where input arrives, never in the fold —
  pinki authenticates nobody, and a joined ledger may carry an amend written by
  something looser.
- **A resolved promise cannot be amended.** The first resolve wins and ends it; there
  is no horizon left to move.

### Testing

- **201 tests on the released tree** — 118 unit, 83 driving the real binary — at
  **98.60%** line coverage against CI's 97% floor. The two counts below are what each
  PR reported on its own branch; this is the union.

- **158 tests** — 96 unit, 62 driving the real binary — including the three-step
  escalation ladder from #9 end to end, and the forward-tolerance property tested
  where it actually lives: a real ledger *file* carrying a line of an unknown type,
  read by the real binary, folding to the same answer the known events alone give. The
  deliberately uncovered lines at the end of `tests/cli.rs` are unchanged in kind;
  their line numbers moved.

- **159 tests** — 94 unit, 65 driving the real binary — at **98.04%** line coverage
  against CI's 97% floor. The uncovered set is eleven lines, enumerated with reasons at
  the end of `tests/cli.rs`.

## [0.1.0] - 2026-08-28

The nucleus: enough of pinki to actually use, and enough tests to believe it.

### Added

- **The vocabulary.** One promise record — `id`, `promise`, `by`, `to`, `on`,
  `until`, `task` — where a debtor owes a creditor a thing by a deadline, and `on`
  points at the promise this one waits on. Deadlines are required: a promise without
  one is a wish.
- **The fold.** State is *computed* from the append-only log, never stored. Seven
  computed states (`conditional`, `detached`, `overdue`, `satisfied`, `cancelled`,
  `released`, `expired`) and one that is only ever published, never computed:
  `violated`. `overdue` is arithmetic — `now > until`, unresolved — and every
  implementation gets the same answer. Assessment is a speech act, attributed and
  timestamped, and pinki publishes contradicting judgments side by side rather than
  letting whoever wrote first win.
- **Six verbs** over a JSONL ledger at `$PINKI_LEDGER` (default
  `./.pinki/ledger.jsonl`): `promise`, `resolve`, `assess`, `ls`, `show`, and `a2a`.
  Satisfying a promise requires evidence that points outward at something a second
  party could go and look at; abandoning one requires a reason. Both rules are
  enforced at the edge where input arrives, never in the fold — which has to be able
  to read a ledger somebody else wrote.
- **Two A2A emitters**, `a2a card` and `a2a task`, writing the AgentCard extension
  declaration and the URI-prefixed `metadata` block to stdout. They call nothing:
  getting a block to a peer is the job of the A2A client you already run.
- **Exit codes as a contract.** `0` success, `1` operational failure, `2` malformed
  input or usage — matching what clap's own parse errors return. Errors go to
  stderr, so `--json` and both `a2a` verbs stay pipeable under every outcome.

### Security

- **The no-network invariant is structural, not a promise.** DESIGN.md §7 says pinki
  makes no network calls, and the dependency list is what enforces it: nothing in the
  tree — `clap`, `serde`, `serde_json`, `jiff` with default features off — can open a
  socket. No HTTP client, no async runtime, no TLS stack, no DNS resolver, and no
  transitive path to one. A tool that cannot carry a message cannot distort one.
  Adding a dependency that *can* reach the network breaks this even if no call is
  ever written; audit `cargo tree`, not just the source.

### Testing

- **134 tests** — 80 unit, 54 driving the real binary against a real ledger file —
  at **97.99% line coverage** (97.60% region). CI gates at 97%.
- The ten lines that remain uncovered are enumerated with reasons at the end of
  `tests/cli.rs`. All ten are unreachable defensive arms, the `is_terminal()` refusal
  that needs a tty no test harness has, or the failure arm of an assertion that does
  not run while the suite is green. An unexplained gap and a deliberate one look
  identical in a coverage report; these are on the record as deliberate.

[Unreleased]: https://github.com/azigler/pinki/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/azigler/pinki/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/azigler/pinki/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/azigler/pinki/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/azigler/pinki/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/azigler/pinki/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/azigler/pinki/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/azigler/pinki/releases/tag/v0.1.0
