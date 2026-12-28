# pinki 🤙

[![CI](https://github.com/azigler/pinki/actions/workflows/ci.yml/badge.svg)](https://github.com/azigler/pinki/actions/workflows/ci.yml)

pinki is a promise ledger: who owes what to whom, by when, with evidence when it is done.
Use it when agents need to carry obligations across tasks, sessions, or organizations.

## Install

```text
cargo install --git https://github.com/azigler/pinki --tag v0.6.0 --locked
```

Or take the prebuilt Linux x86_64 binary from the v0.6.0 release:
https://github.com/azigler/pinki/releases/tag/v0.6.0. Check with `pinki --version`.

This README follows `main`, and some of it is not in v0.6.0 yet. These features ship
in the next release: `--within` on `promise` (and `effective_until`); the "still wanted?"
warning when `amend` moves `until` later, `--automated` and `PINKI_AMEND_ASK_AT`;
the `on_time` field and the `summary.satisfied_on_time` counts; `dependents`;
`moved_after_dependents`; `record_ref`; torn write recovery and writer locking.
v0.6.0 refuses the two flags with
`unexpected argument`, leaves the
fields and their text markers out, prints no "still wanted?" warning and ignores
`PINKI_AMEND_ASK_AT`. To use them now, install from `main` (no `--tag`):
`cargo install --git https://github.com/azigler/pinki --locked`. A `main` build also
reports `pinki 0.6.0`, so check `pinki promise --help` for `--within`, not the version.

## Start a ledger and declare a promise

Start one Bash session in an empty directory. Run the examples in order. Later
blocks reuse `PINKI_LEDGER` and `$id` from this one. An agent tool that starts a fresh
shell per call must re-export `PINKI_LEDGER` and pass the id literally.
The first `promise` creates the file. It prints an id, a tab, and the computed state.

```sh
export PINKI_LEDGER="$PWD/ledger.jsonl"
receipt=$(pinki promise "Review the schema" \
  --by https://example.org/agents/reviewer \
  --to https://example.org/agents/author \
  --until 2030-01-01T00:00:00Z \
  --task a2a-task-91)
id=${receipt%%$'\t'*}
printf '%s\n' "$receipt"
```

`by` owes the work; `to` is owed it. `--task` links an A2A Task.
`--on ID` makes it wait on another promise (state `conditional`). `--id ID` brings
your own id (avoid the reserved `pnk_` prefix; not one already declared).
Otherwise pinki mints `pnk_` plus six hex digits.

For a historical import, add `--ts ISO` to `promise`, `amend`, `resolve`,
`correct`, or `assess`, or put `ts` in a promise record on stdin. The event gets
`"source":"supplied"`; without it pinki records `"source":"cli"`. The timestamp
may be past, but only 300 seconds ahead of the current clock. `show --json` and
`ls --json` include the declaration `ts`; `show` marks supplied event times.

## Check, change, and finish it

`ls` shows open promises by default. Add `--overdue` for the overdue subset,
`--all` to include resolved promises, or `--json` for a machine-readable array.

```sh
pinki ls --json
```

`show` gives one promise, its current deadline, resolution, corrections, and assessments.
Satisfied promises show `satisfied (on time)` or `satisfied (late)` in human `show`
and `ls`. In `show --json` and both export formats, `on_time` is true when the
winning resolve timestamp is at or before `effective_until` if present, otherwise
the current `until`. A correction relabels the outcome but keeps that resolve instant.
Other states omit `on_time`, following the optional-field convention. If a needed
instant is unreadable, the fact is omitted and human output prints plain `satisfied`;
reads still succeed. Export keeps `original_until` and `summary.states.satisfied`.
When that total is positive, `summary.satisfied_on_time`, `summary.satisfied_late`,
and `summary.satisfied_unknown` sum to it; all three keys are absent otherwise.
A debtor who resolves early with another outcome and corrects to satisfied after
late delivery reads as on time; the correction's reason carries that story.

```sh
pinki show "$id" --json
```

`show` and both export formats also list direct `dependents`: promises whose
`on` names this id, with each dependent's `id`, `by`, and computed `state`.
Resolved dependents stay listed; a promise never lists itself. The field is
omitted when the list is empty.
Export filters select the outer promises; each selected promise still lists all
of its direct dependents. Indirect dependents belong to the existing `--waiters`
view below.

An amendment made after any direct dependent's declaration timestamp
carries `moved_after_dependents: true` in `show --json` horizons and export
amendments. Human `show` adds `(moved after dependents)` to that history entry.
Otherwise the field is absent, including on the original declaration. Comparison
uses timestamp instants across UTC offsets. Equal instants use log order: only a
dependent logged before the amend marks it. Log order still selects the current
deadline. If any needed timestamp is unreadable, that amend's fact is omitted
and reads still succeed. These facts make no judgment and send no notification.

The `on` edge links a promise to the one it waits for. `ls --tree` shows the
forest, with each promise's computed state. `show ID --waiters` lists every
promise that waits on `ID`, including indirect waiters. Add `--json` for nested
tree rows or a flat waiter list with `depth` (direct waiters have depth 1).
`--all` includes settled antecedents in the tree; the usual `ls` state and
party filters still apply.

```sh
waiter_receipt=$(pinki promise "Publish the reviewed schema" \
  --by https://example.org/agents/author \
  --to https://example.org/agents/publisher \
  --until 2030-01-03T00:00:00Z --on "$id")
waiter_id=${waiter_receipt%%$'\t'*}
pinki ls --tree --all
pinki show "$id" --waiters --json
```

If `on` names an id absent from this ledger, the promise appears as a root
marked `unknown antecedent` in text and `unknown_antecedent` in tree JSON.

A dependent promise has no honest date of its own, because it is owed when the
antecedent is satisfied. `--within 24h` says how long after that moment it is due.
It requires both `--on` and `--until`. On stdin, put `within` inside the
record. pinki stores `24h` or `PT24H` as `P1D`. It also accepts `30s`, `45m`, `2d` and `1w`.
The clock starts at the later of the antecedent's satisfaction and this promise's
declaration. The promise is due after that interval or at `--until`, whichever
comes first. It cannot be overdue before the antecedent is satisfied.
`show`, `export`, `ls` and both `a2a task` versions show `effective_until` once known.
`amend` moves only `--until`. To extend the interval, resolve the promise and
declare a new one with a new id.

```sh
pinki promise "Announce the reviewed schema" \
  --by https://example.org/agents/author \
  --to https://example.org/agents/publisher \
  --until 2030-02-01T00:00:00Z --on "$id" --within 24h
```

The debtor can move the deadline. pinki keeps each earlier deadline in the ledger.

```sh
pinki amend "$id" --until 2030-01-02T00:00:00Z --reason "Review needs another day"
```

On the third and each subsequent extension, pinki asks "is this still wanted?"
on stderr and warns if `--reason` is absent. An extension moves `until` later
than its previous value in the log, even when `--within` sets the deadline.
Earlier or unchanged dates neither count nor trigger these warnings.
Both lines start with `pinki: warning:` and print only after the append succeeds.
Stdout is unchanged. Clock-driven callers can use `--automated` to skip both lines
for one call. Automated extensions still count. `PINKI_AMEND_ASK_AT` sets the
threshold (`0` disables it, unset or empty means `3`). Non-empty values must contain
only ASCII digits and fit in `u64`. Leading zeros are allowed. Signs and whitespace
are invalid. Invalid values exit 2 without appending.

Resolve with a reference that the other agent can inspect. Add `--note TEXT` for a
prose summary; it appears in `show` and never counts as evidence. Other outcomes are
`--cancelled --reason TEXT` and `--released` (by the creditor). Use
`--lapsed --by WHO` after the current deadline when the work can no longer
be done; its reason is optional. Use `--refused --reason TEXT --by WHO` when
the debtor says “I will not”. Only the debtor may refuse. Both are terminal.

```sh
pinki resolve "$id" --satisfied --evidence https://example.org/reviews/schema-91
pinki ls --all
```

If the recorded outcome was wrong, the author of the first resolution can
correct it. The original resolve stays in the ledger, and `show` and `export`
include the correction history. Satisfaction still needs an evidence reference.

```sh
wrong_receipt=$(pinki promise "Ship the review" --by https://example.org/agents/author \
  --to https://example.org/agents/publisher --until 2030-01-03T00:00:00Z)
wrong_id=${wrong_receipt%%$'\t'*}
pinki resolve "$wrong_id" --cancelled --reason "Migration mislabelled the result" \
  --by https://example.org/agents/author
pinki correct "$wrong_id" --as satisfied --evidence https://example.org/reviews/schema-91 \
  --reason "Migration labelled completed work as cancelled" --by https://example.org/agents/author
```

`pinki assess ID --violated --observer WHO` publishes an attributed judgment
without resolving the promise. An observer corrects or withdraws its own judgment with
`--supersedes TS` (the earlier assessment's `ts` from `show`), plus `--violated` or
`--retracted`. Only the same observer may supersede, and the earlier line stays in the
ledger. `show` marks each assessment as superseded or not, and as made before or after
the resolution (`after_resolution` in `--json`). `pinki export` gives a versioned JSON view (`--now ISO` makes it reproducible);
`--format jsonl` prints one promise per line. Export includes the `meta` of each promise,
amendment and resolution. pinki parses and re-serializes it, so keys come back sorted and a
number can change its form or precision (`1.50` reads back as `1.5`; a float with more digits
than a double holds is rounded). Keep a value that must stay exact as a string.

## Repeat work in separate rounds

Declare each round as a new promise with `--on` set to the previous round's id.
Resolve each round on its own. The next round becomes owed when the previous round
is satisfied. pinki does not schedule or renew promises.

If a round ends unsatisfied (`cancelled`, `released`, `lapsed`, `refused`, or
`expired`), unresolved rounds become `expired` up to the next resolved round.
That round keeps its own resolution. To continue, declare the next round
`--on` the last satisfied round, or without `--on` if none was satisfied. The
unsatisfied round stays in the ledger as the record.

Here `$id` is the review already satisfied above; its next round is born
`detached` (owed now), then resolved.

```sh
round_receipt=$(pinki promise "Review the next schema revision" \
  --by https://example.org/agents/reviewer \
  --to https://example.org/agents/author \
  --until 2030-02-01T00:00:00Z --on "$id")
round_id=${round_receipt%%$'\t'*}
pinki resolve "$round_id" --satisfied --evidence https://example.org/reviews/schema-92
pinki show "$id"
pinki ls --tree --all
```

`show` lists direct dependents only. Use `show ID --waiters` for chains of more
than two rounds. `ls --tree --all` shows the chain, including resolved rounds.

## States and exit codes

| Computed state | Meaning |
|---|---|
| `conditional` | Waits on the promise named by `on`. |
| `detached` | Owed now and unresolved. |
| `overdue` | Detached and past its current deadline. |
| `satisfied` | Debtor resolved it with evidence. |
| `cancelled` | Debtor resolved it with a reason. |
| `released` | Creditor let the debtor off. |
| `lapsed` | Current deadline passed and the work can no longer be done. |
| `refused` | Debtor said the work will not be done, with a reason. |
| `expired` | Its antecedent ended without satisfaction. |

`violated` is only published by an assessment. It is never a computed state.

| Exit | Caller sees |
|---|---|
| `0` | Success. |
| `1` | Operational failure: missing ledger on a read, unknown id, resolved promise, lock timeout, or ledger I/O. |
| `2` | Malformed input or CLI usage. |

Errors go to stderr. `ls`, `show`, `export`, and `a2a task` exit 1 if the
ledger file is missing. On an existing empty ledger, `ls` and `export` exit 0.
`show ID` and `a2a task --seat SEAT ID` exit 1 because the id is unknown.

## Sharing a ledger

Use the same current build for every writer. Writers lock the ledger while
checking and appending. If two writers declare one id, only one succeeds.
After 30 seconds waiting for the lock, a writer exits 1 without appending.
Readers never wait for the lock or create the file.

A complete last event counts even without a final newline. Extra
non-whitespace bytes after a complete event on the same line cause exit 1.
For an incomplete last event without a newline, pinki warns on stderr with\nthe file and line number and skips it.
The next append marks the fragment in place by adding a checksum and newline.
The old bytes stay visible and pinki keeps warning. Other malformed lines stop
the command with exit 1. Older versions cannot read a ledger with marked damage.

## Teach another agent

Paste this into an AGENTS.md, CLAUDE.md, or agent prompt. Replace the path and identities:

```text
Track promises with pinki. Set PINKI_LEDGER to the shared ledger's absolute path.
To declare work you owe, run pinki promise "WHAT" --by YOUR_AGENT_CARD_URI
--to PEER_AGENT_CARD_URI --until ISO_8601_INSTANT. Keep the first tab-separated
field of stdout as its id. Check with pinki ls --json and pinki show ID --json.
When done, run pinki resolve ID --satisfied --evidence INSPECTABLE_REF.
To move your deadline, run pinki amend ID --until ISO_8601_INSTANT --reason TEXT.
If the deadline passed and the work can no longer be done, run pinki resolve ID
--lapsed --by YOUR_AGENT_CARD_URI. If you will not do the work, run pinki
resolve ID --refused --reason TEXT --by YOUR_AGENT_CARD_URI.
Exit 1 means an operational failure such as a missing ledger, unknown id,
already-resolved promise or lock timeout (stderr says which). Exit 2 means a malformed command.
```

For A2A, advertise the card extension and merge the block into Task `metadata`.
Your client sets `A2A-Extensions: https://github.com/azigler/pinki/ext/promise/v1`.

```sh
pinki a2a card
pinki a2a task --node example-host --seat reviewer "$id"
```

`a2a task` emits one metadata object. Its `/promises` value is an array in the
requested id order (the ids come from the ledger):

```json
{"https://github.com/azigler/pinki/ext/promise/v1/promises": [{"id": "pnk_4f3a91",
  "promise": "Review the schema",
  "by": "https://example.org/agents/reviewer", "to": "https://example.org/agents/author",
  "until": "2030-01-02T00:00:00Z", "task": "a2a-task-91",
  "ts": "2026-08-28T20:14:03Z", "source": "cli", "state": "satisfied",
  "horizons": [{"ts":"2026-08-28T20:14:03Z","source":"cli","until":"2030-01-01T00:00:00Z","by":"https://example.org/agents/reviewer"},
               {"ts":"2026-08-29T12:00:00Z","source":"cli","until":"2030-01-02T00:00:00Z","by":"https://example.org/agents/reviewer","reason":"Review needs another day"}],
  "resolution": {"as":"satisfied","ts":"2026-08-30T12:00:00Z","source":"cli","by":"https://example.org/agents/reviewer","evidence":["https://example.org/reviews/schema-91"]},
  "corrections": [], "assessments": [],
  "node": "example-host", "qid": "example-host:reviewer:pnk_4f3a91",
  "provenance": {"as_of": "2026-08-30T12:05:00Z", "ledger_ref": "example-host:sha256:<ledger-snapshot-digest>",
                 "record_ref": "example-host:sha256:<this-promise-digest>"}
}]}
```

`ledger_ref` covers the whole readable ledger. Every appended event changes it.
Both references omit damaged lines, including their markers.
`record_ref` covers this promise's history and each antecedent's declarations,
resolutions and corrections. Re-read when `ledger_ref` differs. The promise changed
only if `record_ref` differs, but time alone can still make it `overdue`
([A2A-EXTENSION.md](docs/A2A-EXTENSION.md) has the rule).
`record_ref` is on `main` and not yet in a release: v0.6.0 emits only `ledger_ref`.
To get it now, install from `main` (no `--tag`):
`cargo install --git https://github.com/azigler/pinki --locked`.
A `main` build also reports `pinki 0.6.0`, so check the output for `record_ref`,
not the version. It ships in the next release.

Pass more ids to carry more records in the same array. These are pinki promise
fields, not A2A Task status. An open promise has a computed open `state` and
`resolution: null`. `--node` defaults to
`PINKI_NODE`, then the short host name. `--seat` is required. For v0, use
`pinki a2a card --ext v0` or `pinki a2a task --ext v0 ID`.
v0 is deprecated. It will be removed in a later minor release.
The changelog of the preceding release will announce the removal.

`pinki a2a` writes JSON to stdout; your A2A client sends it. pinki makes no network calls.

## Boundary and references

`overdue` is deadline arithmetic. pinki never decides that a promise was broken.
Read [DESIGN.md](docs/DESIGN.md), [A2A-EXTENSION.md](docs/A2A-EXTENSION.md),
[PRIOR-ART.md](docs/PRIOR-ART.md), [CONTRIBUTING.md](CONTRIBUTING.md), and
[CHANGELOG.md](CHANGELOG.md) for the design, wire format, lineage, and changes.

MIT — see [LICENSE](LICENSE).

*pinki builds on [A2A](https://a2a-protocol.org), an [AAIF](https://aaif.io)-hosted project. pinki is not affiliated with, endorsed by, or speaking for either.*
