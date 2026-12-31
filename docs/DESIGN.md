# pinki — design

> Status: **v0 draft, nothing is stable.** This document is the nucleus. If a
> feature is not in here, it is deliberately not in pinki.

pinki is three separable layers. Each one is adoptable without the ones below it.

1. **A vocabulary** — what a promise is, and the states it can be in.
2. **An A2A binding** — how that vocabulary rides [A2A](https://a2a-protocol.org)
   without changing it, using only the three surfaces A2A sanctions for extensions:
   the `capabilities.extensions` declaration on the AgentCard, the `A2A-Extensions`
   request header, and URI-prefixed keys in `metadata`. Full spec:
   [A2A-EXTENSION.md](A2A-EXTENSION.md).
3. **A CLI over an append-only log** — the reference implementation.

You can adopt (1) alone and write your own tooling. You can adopt (1)+(2) and
interoperate over A2A without ever running pinki. The third layer is the smallest
thing that makes the first two usable on a Tuesday.

---

## 1. The record

One record type. A promise.

```json
{
  "id":      "pnk_4f3a91",
  "promise": "hand back a reviewed schema",
  "by":      "https://example.org/agents/reviewer",
  "to":      "https://example.org/agents/author",
  "on":      "pnk_0c2b77",
  "until":   "2026-09-01T17:00:00Z",
  "within":  "P1D",
  "task":    "a2a-task-9c1f0e"
}
```

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | Stable identifier. Opaque. |
| `promise` | yes | Free text. The thing owed. pinki never parses it. |
| `by` | yes | The **debtor** — who owes. An A2A AgentCard identity. |
| `to` | yes | The **creditor** — who is owed. |
| `on` | no | Antecedent: the `id` of another promise. Absent means born owed. |
| `until` | yes | Deadline, ISO-8601. With `within`, the debtor's outer bound: "at the latest". |
| `within` | no | With `on` only. An ISO-8601 duration (`P1D`, `PT45M`, `P2D`) from the later of antecedent satisfaction and this declaration. |
| `task` | no | The A2A `Task.id` this promise is *about*, when there is one. |
| `meta` | no | An opaque object, carried and never interpreted. See below. |

`task` is the one place the vocabulary reaches toward A2A, and it is deliberately
optional and one-directional. A promise may be about a Task, but it does not live
inside one: pinki works with no A2A anywhere, and an obligation can outlive the Task
that occasioned it. When `task` is set, the same record should also appear in that
Task's `metadata` — see [A2A-EXTENSION.md](A2A-EXTENSION.md).

Three deliberate absences:

- **No status field.** State is computed from the log, never stored. A record you
  are handed is enough to know what it says, never enough to know where it stands.
- **No `created` field.** The `promise` event's own `ts` already carries it. Storing
  it twice invites the two copies to disagree.
- **No priority, no tags, no assignee, no project.** Those are your orchestrator's
  business. pinki holds the obligation and nothing else — and `meta`, below, is where
  they cross the seam without pinki acquiring an opinion about them.

### `meta` is the one open door

Everything above it is closed. `meta` is not.

```json
{
  "id":      "pnk_4f3a91",
  "promise": "hand back a reviewed schema",
  "by":      "https://example.org/agents/reviewer",
  "to":      "https://example.org/agents/author",
  "until":   "2026-09-01T17:00:00Z",
  "meta":    { "by": "scheduler", "kind": "nudge", "ref": "run-4131" }
}
```

`meta` is an optional JSON **object**, and pinki does exactly three things with it:
stores it, hands it back, and never reads it. Not one key inside it is interpreted,
by the fold or by anything else.

> **The arithmetic fields stay closed; `meta` is the one open door; the fold never
> reads it.**

Both halves are load-bearing. A system adopting pinki already has rows carrying
provenance — which component declared this, on whose behalf, under which policy,
citing what — and the other fields above have nowhere to put any of it. With no door,
adoption means projecting all of that away at the seam, and §4's "the log is the whole
system" quietly becomes *most* of it. With the door in the wrong place — a field the
fold consults — §3's "any two implementations produce the same answer" stops being
true, because the second implementation would have to agree about a field it has never
heard of.

The rules are all shape and no content:

| Rule | Why |
|---|---|
| It must be an object | A consumer has to be able to take the one key it understands and leave the rest alone. That is what makes `meta` safe to ignore. |
| It may not be empty | `"meta": {}` is provenance offered and left blank. Omit it instead: an absent `meta` writes no key at all. |
| It is capped at 8 KiB, measured on its canonicalized, compact serialized form after parsing — not on the literal `--meta` input bytes | A ledger line is a line. Provenance is a handful of short keys; a payload belongs behind a reference *in* `meta`, not inside it. |
| Nothing else | Nesting, arrays, nulls, keys pinki has never heard of — all fine. Opaque means opaque. |

A `meta` that breaks one of the first three is malformed input: exit 2, nothing
appended, like every other refusal at the edge (§5).

Because the cap is measured post-parse, a caller doing their own byte-budgeting
should expect whitespace stripped and keys sorted before the measurement is taken
— padding the literal `--meta` argument with whitespace does not spend any of the
8 KiB; only what survives parsing does.

**Compatibility.** A ledger containing `meta` needs this version or later to be
read without silent loss: the installed v0.1.0 reads such a ledger fine — correct
states, exit 0 — but `meta` is silently absent from every surface it prints, and
v0.1.0 cannot write `meta` at all (no `--meta` flag; the stdin form is refused,
which is issue #6 itself). See the CHANGELOG's Compatibility section for the full
transcript.

One honest limit. `meta` is held as a JSON object and re-emitted with its keys
**sorted**. A number can change form or lose precision on a round trip.
Store values that must stay exact as strings.

A second honest limit, in the same spirit: if your input JSON repeats a key inside
`meta`, the parser keeps only the last occurrence (`serde_json`'s documented
last-wins behavior) — silently, before pinki ever sees the object.

Every event may carry a `meta`, not only the record — see §4.

### The id is opaque, and that cuts both ways

`id` says *opaque* in the table above, and pinki means it about its own ids too.
There is exactly one id field, and it holds one of two things:

- **A minted id**, when you do not say otherwise: `pnk_` plus exactly six lowercase
  hex digits. Short and typeable, and minted by asking the ledger which ids are
  already spoken for rather than by trusting the size of the space.
- **An id you brought with you**, via `pinki promise --id` (or `"id"` in the record
  on stdin): any non-blank string with no whitespace, no control characters and no
  invisible characters, up to 128 characters.

The permissiveness is the point. Anyone arriving with an existing obligation ledger
has an id space that other systems already reference, and an `--id` that refuses it
turns adoption into a permanent side table mapping their ids to ours — a second copy
of the identity of every promise, maintained forever, for no gain. The join in § 7
wants the same thing from the other direction: it is keyed by promise id, so two
parties who did not both mint here can only key it if pinki will hold the key they
share.

Four rules, and they are the only ones:

- **No whitespace, no control characters, and not blank.** The id is a column in
  `pinki ls`, the first field of the tab-separated line every mutating verb prints,
  and the key two ledgers are joined on. Those are the uses; these are the rules that
  keep them working. Nothing else about the shape is pinki's business.
- **No invisible characters.** A character with the Unicode
  **`Default_Ignorable_Code_Point`** property — zero-width spaces and joiners, the
  bidi controls, variation selectors, tag characters, soft hyphen, the Hangul fillers
  — is refused. This is its own rule because neither of the two above catches it:
  U+200B ZERO WIDTH SPACE is `White_Space=No` despite the name, and none of these are
  control characters. Without it, two ids that are **not equal** can be
  **indistinguishable** — in `pinki ls`, in a terminal, in a code review, and to
  whoever is deciding whether the join in § 7 matched. An identifier whose equality
  the eye cannot check is not a handle. Non-ASCII is otherwise entirely fine: this is
  a rule about invisibility, not about script. (The set is Unicode 16.0.0's, carried
  as a 17-range table in `src/id.rs`; a later Unicode version that adds to the
  property needs that table updated.)
- **At most 128 characters.** A bound rather than a taste — a UUID is 36, a URN
  comfortably under 100 — chosen so a ledger line stays something a human reads with
  `less`. It is not a claim that 129 would be meaningless; it is a refusal to let the
  field grow without anyone deciding it should.
- **Unique within the ledger.** Declaring an id the ledger already declares is
  refused, minted or supplied alike: that is § 4's first-declaration-wins guard, and
  it does not care which space the id came from. The six-hex space never had a
  collision check worth the name; this is it.

`pnk_` is reserved for the ids pinki mints, so a supplied id wearing that prefix
without being six lowercase hex digits is refused. That reservation is small and it
buys something specific: "was this minted here?" stays an answerable question from
the id alone, which is what lets an unknown-id error tell a typo (`pnk_bogus` could
never have been declared) apart from a plain lookup miss (`pr-2026…` simply is not in
this file). An adopter loses nothing by it — an id space that already begins `pnk_`
is pinki's own.

There is deliberately **no `external_id` field**. Two id fields is two ways to name
one promise, and every reader then has to decide which one the `on` edge, the join,
and the A2A `metadata` block key on. One field, opaque, is the smaller thing that
works.

### `within` is a horizon relative to the antecedent

A dependent promise (`on` set) has no honest absolute date: it is owed when another
promise is satisfied, and nobody knows when that is. A guessed `until` is then what
gets amended, again and again. `within` states the real horizon: "24 hours after the
antecedent is satisfied". `pinki promise ... --on X --within 24h` stores
`"within":"P1D"`. The key sits after `until` and is absent when not given, so a ledger
without it is unchanged.

**Accepted units, and the one stored form.** The CLI takes `<int>s`, `<int>m`,
`<int>h`, `<int>d` and `<int>w`, or an ISO-8601 duration with weeks, days, hours,
minutes and seconds (`P1W`, `PT90M`, `P1DT12H`); the same units, short or long. A day
counts as 24 hours. pinki parses to a whole number of seconds and stores exactly one
spelling: `P<n>D` if the count divides by 86400, else `PT<n>H` if by 3600, else
`PT<n>M` if by 60, else `PT<n>S`. So `1w`, `P1W` store `P7D`; `24h`, `PT24H0M0S`,
`PT86400S` store `P1D`; `PT007H` stores `PT7H`. Fractions and commas (`PT1.5H`,
`PT1,5H`), zero, negative values, anything over 3650 days, and **months and years**
(no fixed length) are usage errors; so is `within` without `on`. Nothing is appended.

A promise with `within` has two phases:

1. **Before X is satisfied** an unresolved dependent is
   `conditional`, never `overdue` (even past `until`), and it is `expired` when X ends
   unsatisfied. There is no computed horizon yet.
2. **Once X is satisfied** the relative clock starts at `t0 = max(t_sat, declared)`.
   `t_sat` is the ledger instant at which X first reads satisfied: the `ts` of X's
   winning satisfied `resolve`, or, when X became satisfied through a `correct`, the
   `ts` of that `correct`. `declared` is the dependent's own declaration `ts`. The
   **effective horizon** is `min(until, t0 + within)`, and `overdue`, `on_time` and the
   `lapsed` check all read against it. So a dependent declared after X was satisfied
   gets its full `within` from its own birth. A `correct` that leaves X satisfied keeps the
   earlier `t_sat`. Losing satisfaction stops the clock. Regaining it sets a new
   `t_sat` at that correction.

`until` stays required, so §1's "a promise without a deadline is a wish" still holds,
and so does every old reader: a build that does not know `within` ignores the key and
judges the promise against `until`, the outer bound. With `within`, `until` means "at
the latest, whatever X does". It is a ceiling, not a guess, and it is the date to
amend if the ceiling itself moves.

What the other rules say, with no new rule added:

- X is `cancelled`, `released`, `refused`, `lapsed` or `expired`: the existing `on`
  rule makes an unresolved dependent `expired`. No effective horizon is computed.
- X is `overdue`: an unresolved dependent stays `conditional`.
- `amend` moves `until` only. `within` never changes; to change it, declare a new
  promise. After an amend the effective horizon is `min(new until, t0 + within)`. Once
  `t0 + within` is earlier, extending `until` cannot extend the deadline.
  The CLI then appends the amend and warns that the deadline did not move.
- Without a distinct, satisfied antecedent, or if a required instant or duration
  cannot be read or the addition overflows, the fold uses `until` alone.

`show` prints `within` and, once known, `effective`. `effective_until` is the
computed absolute instant, absent before X is satisfied and absent for a promise with
no `within`. It is in `show --json`, `export`, `ls --json` rows (flat and `--tree`) and
both `a2a` blocks, as a sibling of `state` and never inside the verbatim record; `ls`
text and `ls --tree` print it after the `until` as `(effective <instant>)`. A reader
that shows `overdue` beside a future `until` must use this field, not compute from
`until`. An older pinki (0.6.0) reads a ledger that holds `within` without error: it
ignores the unknown key and sees only the outer bound `until`. With X open, 0.6.0 and
the new build both say `conditional`. With X satisfied, 0.6.0 says `detached` where the
new build may say `overdue`, because only the new build reads the relative horizon.

### `until` is required, and that is opinionated

It is the one place pinki insists. A promise without a deadline cannot be checked
by anyone, which makes it a wish. A2A's core has no deadline anywhere — `TaskStatus.timestamp`
records when a status *happened*, never when anything is *due* — so this is the
single field the extension exists to add.

---

## 2. The graph

`on` is the only edge, and it is the whole point.

```
  pnk_0c2b77   author  →  reviewer   "send the draft schema"      until 08-30
       │
       └── on ── pnk_4f3a91   reviewer  →  author   "hand back a review"  until 09-01
                      │
                      └── on ── pnk_88de10   author → publisher  "ship it"  until 09-03
```

A promise with `on: X` is not owed until X is satisfied. When X is satisfied, the
dependent **detaches** and the clock that matters starts mattering.

This is what separates a promise graph from a task graph, and it is worth being
precise about, because the two look identical in a diagram:

> **A task graph's edges are ordering. A promise graph's edges are obligation
> between named parties.**

A task DAG tells you what must happen before what. A promise graph tells you *who
owes what to whom*, and therefore who is left holding something when a node goes
quiet. The shape of a project versus the shape of a collaboration.

There is exactly one kind of edge because everything that can be depended on is
itself a promise. If you need to condition on something outside the graph — a build
going green, a human replying — someone promises it. That keeps the graph closed,
keeps the record count at one, and means pinki never needs an event bus, a webhook
receiver, or a condition language.

`ls --tree` reads the folded `on` edges as a forest. `show ID --waiters` reads
the reverse edge transitively. Both use the fold's computed states; neither
adds a state or changes the record. An unknown antecedent leaves its dependent
at a marked root until that id appears in the ledger.

---

## 3. The states

The vocabulary comes from the **commitment** literature in multiagent systems, which
worked this out across the 2000s. We borrow it rather than invent a worse one:

- Singh, *A Social Semantics for Agent Communication Languages* (IJCAI-99 workshop) —
  the argument for grounding agent communication in public commitments rather than in
  each agent's private beliefs.
  [PDF](https://www.csc2.ncsu.edu/faculty/mpsingh/papers/mas/ijcai-99-acl.pdf)
- Yolum & Singh, *Commitment Machines* (ATAL 2001, LNCS 2333, pp. 235–247) — a
  commitment as `C(debtor, creditor, antecedent, consequent)`, and protocols expressed
  as the lifecycle of those commitments rather than as legal message orderings.
  [doi:10.1007/3-540-45448-9_17](https://doi.org/10.1007/3-540-45448-9_17)
- Chopra & Singh, *Cupid: Commitments in Relational Algebra* (AAAI 2015) — commitments
  **with deadlines**, and "which are violated?" compiled to a relational query.
  [doi:10.1609/aaai.v29i1.9443](https://doi.org/10.1609/aaai.v29i1.9443)

The state names below (`conditional`, `detached`, `satisfied`, `violated`, `expired`)
are that literature's, used with its meanings. We make no claim about which paper
coined which term — the lifecycle is refined across the line of work above and its
successors, and pinki is a consumer of it, not a historian of it.

pinki splits those states into two kinds, and **the split is the design**:

### Computed states — arithmetic, everyone agrees

Given the same log and `now`, any two implementations produce the same answer.
The deadline is `effective_until` when present, otherwise the current `until`.
A promise's own resolution, as corrected, takes precedence over its antecedent.

| State | When |
|---|---|
| `conditional` | Unresolved and waiting on an open or unknown antecedent |
| `detached` | Owed, unresolved and not known to be overdue |
| `overdue` | Owed, unresolved and `now > deadline` |
| `satisfied` | Work completed with evidence |
| `cancelled` | Work cancelled with a reason |
| `released` | The creditor lets the debtor off |
| `lapsed` | A party reports that the deadline passed and the work can no longer be done |
| `refused` | Resolved by the debtor saying the work will not be done |
| `expired` | Unresolved and the antecedent ended without being satisfied |

### Asserted states — speech acts, attributed to whoever said them

| State | Who says it |
|---|---|
| `violated` | Someone. Never pinki-the-arithmetic. |

**`overdue` is a fact. `violated` is a judgment.** The gap between them is where
every honest design in this space either succeeds or lies.

`now > deadline` is arithmetic; two implementations that disagree about it have a bug.
"This promise was broken" is an assessment: it depends on what counts as done, on
context the record does not carry, and on who is doing the assessing.

Mark Burgess's [Promise Theory](http://markburgess.org/PromiseMethod.pdf) is the
sharpest statement of the constraint. Assessment of whether a promise was kept is
made by an *agent* — the promiser, the promisee, or a third party — and every one of
those assessments is subjective, made from that agent's own vantage and its own
imperfect information. No agent's assessment is automatically the true one, and an
intermediary that positions itself as the arbiter has, by construction, acquired the
ability to distort the very thing it claims to certify. (See also Burgess,
[*Cooperation in Human and Machine Agents*](https://arxiv.org/abs/2604.10505), 2026.)

So pinki computes the first column and **publishes, never computes, the second**.
An assessment is a record with an author, a timestamp, and a vantage point. It sits
beside the promise. It does not overwrite it, and it does not win.

Two observers may publish contradicting assessments of the same promise. pinki will
show you both. That is not a bug in pinki; it is the actual state of the world, and
a tool that hid it would be lying to you.

**An observer may supersede its own assessment, and nobody else's.** A wrong judgment
that its author can never correct is not honest, only permanent. An observer whose
mistakes are permanent publishes fewer assessments, later and more hedged (§7). So
`assess --supersedes TS` publishes a new speech act by the same voice. It either
corrects the earlier judgment (`--violated`) or withdraws it (`--retracted`). The
earlier line stays in the log, and readers fold it as *superseded*. This erases nothing,
and it adjudicates nothing: pinki records that the author changed its mind, and it says
nothing about who was right. The same-author rule is the line that keeps it honest.
Another observer who disagrees publishes its own assessment beside the first, as above.
It can never mark someone else's assessment as superseded. The verb refuses that with
the rule cited, and the fold enforces it too (§4).

**An assessment made after the resolution is marked, never refused.** A dispute after
the fact ("the evidence does not show what it claims") is a real speech act, and the
contradicting-observers case above must survive it. But a reader has to be able to tell
a judgment made while the promise was open from one made against a settled record. So
`show` marks each one: `after_resolution` in `--json`, and `made before resolution` or
`made after resolution` in text once the promise is resolved. That is all. Whether the
late judgment matters is the reader's call.

### Refusal has two parties

`resolve --refused` stays terminal on the debtor's word ([#33](https://github.com/azigler/pinki/issues/33),
option 1). The debtor's refusal ends the debtor's obligation and records its reason.
The creditor's answer is its own attributed act. A creditor who disagrees uses
`assess ID --violated --observer WHO`; that assessment never gates the refusal.
A refusal never clears a promise silently: the reason is required and visible
in `show` and `export`.
We weighed a non-terminal `decline` verb and did not adopt it. It would spend the
bloat budget on another verb when the assessment already carries the creditor's view.
The cost is no record for "debtor declined, creditor has not decided yet"; the
creditor's silence is that state.

### Each round is a new promise

Recurring or renewing promises are out of scope. One promise has one current
horizon and one outcome. A recurring promise would need a schedule and partial outcomes, which
pinki does not model. Declare each round as a new promise with `--on` set to the
previous round's id, and resolve each round on its own. This keeps the dependency
rule: the next round becomes owed only when the previous round is satisfied.
If a round ends unsatisfied (`cancelled`, `released`, `lapsed`, `refused`, or
`expired`), unresolved rounds become `expired` up to the next resolved round.
That round keeps its own resolution. To continue, declare the next round
`--on` the last satisfied round, or without `--on` if none was satisfied. The
unsatisfied round stays in the ledger as the record.
Read direct dependents with `show`, longer chains with `show ID --waiters`,
and the full tree with `ls --tree --all`.

---

## 4. The log

Append-only JSONL. Five event types. State is a fold over the log.

### The open list

After an append, the writer can save a disposable copy at `<ledger>.open`.
Readers and writers follow ledger symlinks to use the same copy. The writer
uses `<ledger>.open.tmp` for the new copy. At either name it can replace a
regular file with pinki's open list signature and a version byte. At the
temporary name it can also replace an empty regular file or one that contains
only the beginning of that header.

It copies the original events for open promises and their chains of antecedents,
plus the declaration count and warning locations. The writer renames a new file
into place under the ledger lock. Folding the events and refreshing the copy
keep the lock about 55 ms longer on a ledger of 18,000 rows. Failure to save
the copy leaves the append valid.

For an open list, `ls` checks a version and a BLAKE3 digest covering every byte
of the ledger and the copy's contents, then folds the copied events at the
current time. A missing or invalid copy, or a request for terminal states,
uses the full ledger. Reads never rebuild the copy.

### Interrupted writes

Read by physical line, decoding each separately so a split UTF-8 character
cannot hide earlier events. At an unterminated line, read once more from the
same offset in case a writer has finished. Count a readable event even without
a final LF. Skip blank lines as usual. If a readable event is followed by
anything except JSON whitespace on that line, exit 1 and name the line.
If an unterminated line has no readable event at the start,
warn on stderr with the file and line number and keep reading the intact events.

The next writer appends a unit separator (byte `0x1f`), `pinki-torn-sha256:`,
the 64 lowercase hex digits of SHA-256 over the fragment and an LF before its
event. This keeps every byte in place. The separator cannot occur unescaped in
JSON. If that append also tears before the LF, the next marker covers the entire
remaining fragment, including any partial marker. Only a matching suffix lets
a reader skip a malformed terminated line. It still warns. An edit that breaks
the checksum or any other malformed terminated line fails with exit 1.
A2A snapshots omit damaged lines so the same events produce the same output.

### Building readers

If a reader keeps a cursor, advance it only after rendering the full range it
consumed. A truncated view must leave the cursor in place, or offer an explicit
peek that does not advance it. Keep one cursor per reader identity: two readers
sharing a cursor each miss part of the stream. A tool that reads, changes, then
writes the log (for example, to compact or trim it) is a second **writer**, not a
reader. It needs merge discipline with every other writer. Append-only readers
leave the log intact.

Every new CLI event has a `source` beside its `ts`: `cli` means pinki stamped the
current second at append; `supplied` means the caller passed `--ts ISO` (or `ts` in
a stdin promise record). All five write verbs accept `--ts`. A supplied timestamp
may be in the past. The CLI refuses one more than 300 seconds beyond its current
clock, citing this rule. It normalizes accepted instants to UTC seconds so an
assessment's timestamp and observer remain a unique reference (§7). This label
describes the write path, not proof that an event happened then (§8.5).

Older lines without `source` keep it **absent** in the read model. Guessing `cli`
would mislabel history written by another tool. `show --json` and `ls --json` expose
the declaration's `ts` and `source`; `show --json` also exposes `source` on each
horizon, resolution, correction, and assessment. Text `show` labels supplied
timestamps and prints known sources on resolution and correction history.
The fold selects events in log order. It compares timestamps for `effective_until`,
`on_time` and `moved_after_dependents`. The CLI accepts supplied event times
before the declaration. Sorting by `ts` can put a resolution before its promise.

```jsonl
{"ts":"2026-08-28T20:14:03Z","type":"promise","id":"pnk_4f3a91","promise":"hand back a reviewed schema","by":"…/reviewer","to":"…/author","on":"pnk_0c2b77","until":"2026-09-01T17:00:00Z"}
{"ts":"2026-09-01T16:40:00Z","type":"amend","promise":"pnk_4f3a91","by":"…/reviewer","until":"2026-09-01T18:00:00Z","reason":"the draft schema landed late"}
{"ts":"2026-09-01T16:02:11Z","type":"resolve","promise":"pnk_4f3a91","as":"satisfied","by":"…/reviewer","evidence":["https://example.org/reviews/91"]}
{"ts":"2026-09-02T09:00:00Z","type":"assess","promise":"pnk_88de10","state":"violated","observer":"…/author","note":"nothing shipped, no reason given"}
```

**`promise`** — speaks a promise into existence.

**`amend`** — moves a promise's `until`, and nothing else. This is §8's second open
question, settled: see §8.2 for why this shape and not the other two.

The **latest** amend sets the current `until` in `ls` and A2A `metadata`.
With `within`, it caps the effective horizon (§1). The fold keeps
**every earlier horizon**, which `show` renders in order.
"This deadline moved twice, says who, when, and why" is one read of the record rather
than an archaeology problem.

Four properties make this small enough to belong here:

- **The declaration is never rewritten.** First declaration still wins; an amend is a
  new line beside it, not an edit to it. A re-declaration is the *silent* version of
  this and stays refused.
- **A reader that skips unknown event types degrades to first-wins** — the horizon the
  promise was born with — rather than to something broken. **v0.1.0 is not such a
  reader**: its parser refuses a ledger containing an `amend` line outright, so a
  ledger with amends in it needs this version or later. That refusal is the reason this
  version is the first *forward-tolerant* one: an event whose `type` it does not know
  is read, warned about on stderr with its line number, and ignored by the fold, so the
  next event type this format grows will not cost anyone the rest of their file. Malformed lines
  outside the interrupted write rule above remain fatal.
- **Only the debtor may amend.** A promise is the debtor's own declaration, so moving
  its horizon is a new act by the same party. A *creditor* or third party who thinks a
  deadline should move is making an assessment, which is a different speech act and
  already has a verb. Like every rule here, this is enforced where input arrives and
  not in the fold: pinki cannot authenticate anyone, and a joined ledger may carry an
  amend written by something looser. The fold reads it and attributes it; the CLI
  refuses to write it.
- **Deadlines move both ways.** The ledger records an earlier deadline just as
  it records a later one.

A resolved promise cannot be amended: the resolution ended it and there is no horizon
left to move. "Latest" means last in the log, regardless of `ts`: a ledger whose lines
are out of order is not one whose clock can be trusted to sort them.

**The third extension asks a question.** On the third and each subsequent move
of a promise's `until` to a later instant, the CLI prints one named stderr line
asking whether the promise is still wanted. Without
`--reason TEXT`, it prints a second line asking for a reason. Both start with
`pinki: warning:` and print only after the append succeeds. It returns success
and prints the same stdout report. This starts as a warning:
making a new check refuse a write needs a later decision.

A weekly audit found 163 chronically extended promises, with slips up to 526 hours.
When asked whether the work was still wanted, one debtor settled all 13 of its open
promises in one pass: two kept with honest dates, two superseded, and nine abandoned.

The question targets repeated delays. Bringing a deadline forward can correct
an overly generous estimate, and changing only the reason adds no delay.
The CLI compares each recorded `until` with the one immediately before it in log
order, starting with the declaration, even when `--within` binds. An earlier or
equal instant, or an unreadable instant on either side, neither counts nor
triggers the question or the reason warning.

Automated extensions count. The CLI keeps `meta` opaque and leaves the fold and
read output unchanged. A watchdog can use `--automated` to skip both lines for
one call. It writes no extra ledger data.
`PINKI_AMEND_ASK_AT` sets the first extension that asks (`0` disables both lines; unset
or empty means `3`). Non-empty values must contain only ASCII digits and fit in
`u64`. Leading zeros are allowed; signs and whitespace are not. Invalid values
are usage errors (exit 2, nothing appended), even with `--automated` or an unknown id.

**`resolve`** — ends one. Five outcomes:

| `as` | Issued by | Requires |
|---|---|---|
| `satisfied` | debtor by default | `evidence`: one or more **references**. **Non-optional.** |
| `cancelled` | debtor by default | `reason`: non-empty text. |
| `released` | creditor by default | nothing. Reason encouraged. |
| `lapsed` | any party, named by `--by` | `now > deadline` (§3). Reason optional. |
| `refused` | debtor, named by `--by` | Non-empty `reason`. |

`lapsed` means the deadline passed and the work can no longer be done. The CLI
checks `resolve --lapsed` against `effective_until` when present, otherwise
the current `until`, using the same `now` as the fold. `refused`
records the debtor saying “I will not”; another party may assess that act but
may not issue it. These checks govern CLI writes. The fold still attributes
and reads a hand-written event, as it does for other outcomes.

`cancelled` was the wrong mapping for both cases. It asserts that the
creditor withdrew the obligation. A clock that ran out and a debtor who
refused are different claims with different authors. This adds no event type
or verb: it adds two words to the existing `resolve` event and `correct`
vocabulary. It fits the one-event, one-verb bloat budget while letting the
ledger state the measured cases truthfully.

A **reference** is anything that points outward at a thing another party could go and
look at, such as a URL, file path, commit SHA or A2A `Artifact.artifact_id`.
For satisfaction, the CLI requires at least one `--evidence` value and checks
only that each value is non-blank. It does not fetch a reference or check that it
exists, and it cannot tell a reference from prose: that would need network access it
does not have, and judgment it does not claim.

That is the one rule pinki is strict about, and it is strict on purpose: "done" that
points at nothing is the exact failure this whole category of tool exists to catch.
`resolve --note TEXT` stores a summary that `show` displays. It never counts as evidence.

Note what pinki does *not* do: for `satisfied`, `cancelled` and `released` it does not
verify that `by` on the resolve event matches a party of the promise. It records who
claimed what. Only `refused` requires the debtor. Enforcement needs authority pinki
does not have and should not pretend to — see §6.

**`correct`** — relabels the *outcome* of the winning `resolve`. The first resolve
still wins as the resolution record: its line, author, timestamp and evidence or
reason remain intact. A later `resolve` still has no effect. A `correct` line names
the same promise, a new `as` (`satisfied`, `cancelled`, `released`, `lapsed` or
`refused`), the winning
resolver's `by`, a required non-blank `reason`, and evidence when `as` is
`satisfied`. Each correction is retained. The latest authorized correction in **log
order** sets computed state, including the state of dependent promises. The fold
ignores corrections before the winning resolve and corrections by another author;
the lines remain visible in history. The CLI refuses those writes. This is the
same-author rule as assessment supersede (§3): only the author of the winning
resolution may correct it. pinki compares the `by` strings; it does not authenticate
the caller. A correction that repeats the current state is a named no-op and appends
nothing. `--ts` has the same provenance and 300-second future limit as other writes.

```jsonl
{"ts":"2026-09-02T10:00:00Z","source":"supplied","type":"correct","promise":"pnk_4f3a91","as":"satisfied","by":"…/reviewer","reason":"migration mislabelled kept work","evidence":["sha:9c1f0e"]}
```

This spends the bloat budget on **one new verb** for a real mislabelled resolution.
It changes one outcome and preserves the proof of both claims. A general edit or
undo verb would have a wider authority surface and make the log harder to read.

**`assess`** — publishes an assessment. Author, state, timestamp, optional note.
Never terminal: an assessed promise stays exactly as open as it was.

An assessment may also carry `supersedes`: the `ts` of an earlier assessment of the same
promise **by the same observer** (§3).

```jsonl
{"ts":"2026-09-03T10:00:00Z","type":"assess","promise":"pnk_88de10","state":"retracted","observer":"…/author","note":"the work shipped; I missed it","supersedes":"2026-09-02T09:00:00Z"}
```

The reference is `ts` plus the event's own `observer`, and the observer is not repeated.
That pair is what the log already carries, so a superseding line needs no new id space.
It also survives a join: concatenating two ledgers changes every line's index, and it
changes no line's `ts`. A line index would break on exactly the join §7 relies on. The
fold reads `supersedes` with four rules:

- **Same author.** It matches only lines whose `observer` equals the superseding line's.
  A `supersedes` that names someone else's assessment matches nothing, so even a
  hand-written line cannot erase another observer's judgment.
- **Backward only.** It matches only lines earlier in the log. A line cannot supersede
  something written after it, so there are no cycles to resolve.
- **First supersede wins.** When two later lines name the same assessment, the first
  one in the log is the one recorded as replacing it, as with `resolve`.
- **First matching prior wins.** If a hand-written ledger has two earlier,
  unsuperseded assessments by one observer at the referenced `ts`, one superseding
  line marks only the first match in log order. A later superseding line can mark
  the next unsuperseded match. The verb refuses this ambiguity for its own writes.

`retracted` is the state word for a withdrawal. It is a judgment about the observer's
own earlier speech act, not about the promise, so the verb accepts it only with
`--supersedes`. A reader older than this field ignores `supersedes`, which is serde's
default for a key it does not know. It shows the two lines side by side, unmarked,
which is what it showed before.

"After the resolution" is **log order**: an assessment appended after the winning
`resolve` line. As with an amend's "latest", timestamps do not affect this choice.

**Unknown event types.** A reader that meets a `type` it does not know keeps the line,
says so on stderr with its line number, and folds without it. This rule applies
only to readable events. The interrupted write rule above governs damage.

**`meta` on any of the five.** §1's open door is not only the record's. Amending,
resolving, correcting and assessing carry their own provenance in an adopting system — which
component moved this horizon, which resolved it, on whose behalf, citing what — and
that provenance belongs to the *act*, not to the promise, so it rides the event that
performed it:

```jsonl
{"ts":"2026-09-01T16:45:00Z","type":"amend","promise":"pnk_4f3a91","by":"…/reviewer","until":"2026-09-01T18:30:00Z","reason":"nudge 2","meta":{"attempt":2,"by":"expected-gap-watchdog"}}
{"ts":"2026-09-01T16:02:11Z","type":"resolve","promise":"pnk_4f3a91","as":"satisfied","by":"…/reviewer","evidence":["https://example.org/reviews/91"],"meta":{"by":"expected-gap-watchdog","cites_ref":"sha:9c1f0e"}}
```

An escalation ladder is the clearest case: it is the thing that writes most amends, and
it is exactly the writer with provenance to carry — which rung this is, on which
attempt, under which policy. A ladder whose reasons survive the seam but whose
provenance does not has been made to project away the half that says who was nudging,
which is the gap §1 opened this door to close. `show` hands it back under the horizon it
belongs to (`horizons[].meta`, and one line under that horizon in the text block); the
declaration's own horizon carries none, because a promise's provenance is the record's
`meta` and one fact should not be answerable in two places.

Always last on the line, always optional, always opaque — §1's three shape rules, and
no interpretation anywhere. The fold does not read `meta` on any event, which is a
property you can check rather than a promise you have to take: mutate every `meta` in
a ledger and every computed state is identical.

Because state is a fold, the log is the whole system. Copy the file and you have
copied the state. Concatenate ledgers at line boundaries for a joined view.
Before joining, terminate a whole last event or mark a torn tail as above. Truncate it
and you have lied to yourself, which is a property, not a feature.

That claim is also why `meta` exists. "The log is the whole system" is only true for
an adopter if their row can go *into* the log whole; a seam that silently drops the
half pinki has no field for makes it "the log is most of the system", which is a much
weaker thing to build on.

---

## 5. The CLI

Nine verbs. It should feel like a small issue tracker: push JSON in, pull JSON out,
no daemon, no server, no database.

```
pinki promise "hand back a reviewed schema" \
      --by reviewer --to author --until 2026-09-01T17:00Z [--on pnk_0c2b77 [--within 24h]] [--id ID] \
      [--meta '{"by":"scheduler","ref":"run-4131"}']

pinki amend   pnk_4f3a91 --until 2026-09-01T18:00Z [--reason "the draft landed late"] \
      [--automated] [--meta '{"by":"expected-gap-watchdog","attempt":2}']

pinki resolve pnk_4f3a91 --satisfied --evidence https://example.org/reviews/91
pinki resolve pnk_4f3a91 --cancelled --reason "upstream schema was withdrawn"
pinki resolve pnk_4f3a91 --released  --by author
pinki correct pnk_4f3a91 --as satisfied --evidence sha:9c1f0e \
      --reason "migration mislabelled kept work" --by reviewer [--ts ISO] [--meta JSON]

pinki assess  pnk_88de10 --violated --observer author --note "nothing shipped"
pinki assess  pnk_88de10 --retracted --observer author --supersedes 2026-09-02T09:00:00Z \
      [--note "the work shipped; I missed it"]

pinki ls    [--open|--overdue|--all] [--by X] [--to Y] [--tree] [--json]
pinki show  pnk_4f3a91 [--waiters] [--json]
pinki export [--format json|jsonl] [--state STATE]... [--debtor URI] [--creditor URI] \
      [--since ISO] [--now ISO]

pinki a2a card  # emit the AgentCard extension block -> stdout
pinki a2a task --node box --seat reviewer pnk_4f3a91  # emit Task metadata -> stdout
```

`ls` filters over computed state: `--open` is everything not in a terminal state
(`conditional` + `detached` + `overdue`); `--overdue` is the `overdue` subset alone.
Terminal states (`satisfied`, `cancelled`, `released`, `lapsed`, `refused`, `expired`)
are excluded from both and shown by `--all`. Both `ls` and `show` print the current
`until` and any effective horizon. `show` lists every recorded `until`, declaration
first, once there is more than one.

`ls --tree` applies the usual `ls` filters before arranging rows. If a filter
hides an antecedent, its visible dependent starts a root in that filtered
view. Tree JSON nests rows under `children` and marks a missing antecedent with
`unknown_antecedent`. `show --waiters` prints the transitive dependents, not
the named promise; its JSON is a flat array with `depth` starting at 1.
If a later declaration completes a cycle, the forest starts that component at
its first declared promise and prints each promise once.

`export` is a read-only projection for viewers, not a new source of state. JSON is
one `{"format":"pinki-export","version":1,"summary":…, "promises":[…]}` document;
the summary counts selected promises by state. It omits zero counts for `lapsed` and `refused`.
JSONL is one promise object per line, with no summary or header. Each object carries
the current and original `until`, amendments, resolution, assessments, declaration
time, and the `meta` of every act that supplied it. `--state` is repeatable and ORed;
the other filters combine with it, and `--since` includes declarations at its instant.
The fold still selects events in ledger order. Output order is
declaration time then id, with amendment and assessment arrays ordered by event time.
`--now` fixes the overdue boundary for reproducible output; without it, the current
time is used as in `ls` and `show`. The local ledger path is omitted so a copied
ledger produces the same bytes. An assessment remains an attributed speech act, never
a computed `violated` state.

The version 1 assessment object also carries `supersedes` (the earlier line's `ts`)
and `superseded_by` (the replacing line's `ts`) when those relations exist. It carries
`after_resolution: true` when the assessment follows the winning resolution in log
order (§4). Absent `after_resolution` means false. These are optional additions to
the existing version 1 promise shape: readers that use its original fields still
read it, and a ledger with no supersede or post-resolution assessment exports the
same bytes as before. The export only reports the fold's relations; it does not
choose a winning judgment (§3, §7).

Version 1 export also includes `corrections` in log order when present. It omits
that field when empty, so adding correction support preserves bytes for ledgers
with no corrections. The original `resolution` remains the first resolve; each correction carries its outcome, author,
reason, timestamp, source when known, and evidence when supplied.

Version 1 also carries `on_time` on satisfied promises, comparing the winning
resolve instant with `effective_until` if present, otherwise the current `until`.
It is absent for other states or when an instant is unreadable.
The summary includes `satisfied_on_time`, `satisfied_late`,
and `satisfied_unknown` only when `states.satisfied` is positive; they sum to that
total. Direct `dependents` omit self-links and are absent when empty.
`moved_after_dependents` is present only when true, and absent when false or
unknown. It compares declaration and amend instants, using log order to break
equal-instant ties; an unreadable needed instant makes that amend's fact unknown.
These are optional additions: a ledger with none of these facts and no satisfied
promises exports the same bytes as before.

`amend` defaults `--by` to the debtor — the only party §8.2 admits — and refuses an
explicit one that disagrees. `--reason` is encouraged, not required. On the third
and each subsequent move of `until` to a later instant, stderr asks whether the
work is still wanted and warns if a reason is absent. The write still succeeds.
`--automated` skips both lines for one clock-driven move.
`PINKI_AMEND_ASK_AT` changes the threshold (unset or empty means `3`; `0` disables
it). Non-empty values must be ASCII digits that fit in `u64`; leading zeros are
allowed, signs and whitespace are not. Invalid values are usage errors. Provenance
stays in opaque `--meta`, never in the count.

`promise` mints an id unless `--id` gives it one, and an id you give it is opaque —
§ 1's id policy, enforced where the input arrives. Every other verb takes whatever id
the ledger holds; none of them re-checks its shape, because an id that could be
declared has to be resolvable.

`--meta` takes one JSON object and is accepted by every verb that writes a line —
`promise`, `amend`, `resolve`, `correct` and `assess` (§1, §4). On the stdin form of `promise` it
is refused rather than ignored — the record you piped in carries its own `meta`, and
guessing between two answers is how provenance goes missing at exactly the seam this
field exists to keep whole.

The two `a2a` verbs **only write JSON to stdout**. They make no network calls. You
pipe them into whatever A2A client you already run — that is the whole integration
story, and it is why there is no `a2a import`: getting data *out* of A2A is your
client's job, and `pinki promise` reads JSON on stdin like everything else.

The ledger is a file. `PINKI_LEDGER`, default `./.pinki/ledger.jsonl`. The first
`promise` creates it. A read-only `ls`, `show`, `export`, or `a2a task` exits 1 if
the file is missing; an existing empty file reads as empty. `a2a card` needs no
ledger. Writing verbs append JSON events; read verbs print text or JSON. There is
no state anywhere else, no daemon, and no network.

All five writing verbs take an exclusive advisory lock on the ledger file
before reading it. The lock covers the ledger checks, append and refresh of the
open list. A competing writer retries for up to 30 seconds, then exits 1 without
appending.
On Unix, after locking, the writer compares the device and inode of the
open file with the path. If the path changed or disappeared, it reopens
under the same deadline. Closing the descriptor releases the lock,
including on process death. Writers release the lock before printing
warnings or results. Readers never lock. This requires cooperating writers
on a filesystem that supports file locks. An older binary or an editor can
still write without taking the lock.

Use a regular file for appends. On Unix, writers refuse pipes and devices
before reading them because they may never reach EOF. Read-only commands
can still read a ledger from a pipe.

---

## 6. What pinki is not

Each of these is a real thing people will ask for. Each is a no, with a reason.

- **Not a scheduler.** pinki never runs your work, retries it, or nudges anyone.
  It compares the deadline (§3) to `now` when you ask.
  Your orchestrator schedules. pinki records.
- **Not an agent registry.** A2A AgentCards already are one. `by` and `to` are
  card identities and pinki resolves nothing.
- **Not an SLO engine.** [OpenSLO](https://openslo.com/) exists and is good at
  statistical targets over metric streams. A promise is a single obligation with a
  named debtor. Different object.
- **Not a dashboard.** `pinki ls --json` and your own tooling.
- **Not escrow, arbitration, or enforcement.** There is no penalty, no stake, no
  dispute resolution, and no adjudicator. A pinky promise never had one either.
- **Not the truth.** See below.

## 7. The honest limit

The ledger alone is the source of truth. Copying just the ledger still copies
the entire state. Leave `<ledger>.open` behind when copying or joining logs.
The digest detects changes and damage. It does not authenticate a writer.

Two known problems, neither of which pinki solves.

**Commitment alignment.** Chopra & Singh formalized this in *Multiagent Commitment
Alignment* (AAMAS 2009, pp. 937–944,
[ACM DL](https://dl.acm.org/doi/10.5555/1558109.1558143)): a debtor and a creditor observing different histories can
legitimately infer different states for the same commitment, with neither party
mistaken. pinki does not fix that and cannot. What it offers is narrower and
actually achievable: because state is a fold over an append-only log keyed by
promise id, two parties' ledgers can be **joined**, and the diff *is* the
misalignment — visible, enumerable, and small enough to talk about. Making a
disagreement computable is not the same as resolving it, and pinki claims only the
first.

That join is only as available as the key is. It works between two parties who both
run pinki because both ledgers carry ids from the same space; it works between a
pinki ledger and a party who never heard of pinki **only if pinki will hold their
id** — which is why § 1's id is opaque and `--id` takes whatever you already call the
thing. A tool that insisted on minting the key would have offered a join that
requires the disagreement to be between two copies of itself.

**`meta` is not part of the join key, and must not become one.** The join above is on
promise id and nothing else. Two parties holding the same promise will routinely
disagree about its `meta` — each side's provenance describes its own system, which is
the point of the field — and a join that keyed on it would report a misalignment where
there is none. Read the other side's `meta` if it helps you understand what you are
looking at; never diff it to decide whether the promises are the same promise.

**The intermediary problem.** Burgess's objection to any third party in an
obligation is structural, not fixable by good intentions: an intermediary that sits
in the path between two agents is *able* to distort what passes through it, and that
capability alone undermines its standing to certify anything — regardless of how it
behaves. pinki's answer is
positional, and it is enforced by an invariant rather than by a promise of good
behavior:

> **pinki makes no network calls.**

It is a log and a CLI. It is not a proxy, a server, a daemon, or a message bus, and
it is never in the request path between two agents. It cannot distort a message it
never carries. Observation is somebody else's job: whatever A2A client you already
have reads tasks and pipes JSON into `pinki promise` / `pinki assess`, and pinki
records what it is told. When it publishes an assessment, that assessment is signed
as one agent's opinion among the possible ones — which, per Burgess, is the only
honest thing any assessment can be.

**An opinion its author can revise is a more honest one.** If an observer's errors are
permanent and cannot be qualified, it learns to publish less. It assesses later, hedges
more, and stays silent where it is unsure. That is the observer §3 needs least. So an
observer may supersede its own assessment (§3, §4). pinki does not authenticate anyone,
so "same author" means the same `observer` string, the same trust as every other
attribution in the log. The verb refuses a `--supersedes` from a different observer. The
fold ignores one, so a looser writer gains nothing by writing it by hand.

The reference has one known limit. `ts` is to the second, so two assessments by one
observer of one promise in the same second cannot be told apart by it. The verb
refuses a second assessment in that second and asks the observer to retry in a second.
It also refuses an ambiguous reference from a hand-written ledger rather than guess.
It refuses to supersede a line that is already superseded and points at the line that
replaced it, so a run of corrections reads as one chain.

---

## 8. Open questions

Genuinely open, except where a number says otherwise — a settled one keeps its number
so the answer stays where the question was. Opinions wanted — see
[CONTRIBUTING.md](../CONTRIBUTING.md).

1. **The extension URI needs a permanent home.** It is provisional today
   (§ [A2A-EXTENSION.md](A2A-EXTENSION.md)). Ideally it ends up under
   `a2a-protocol.org/extensions/`, which is a process, not a decision we can make.
2. **Moving a deadline — SETTLED: the `amend` event** (§4), on the evidence in
   [issue #9](https://github.com/azigler/pinki/issues/9). v0 shipped none of the three
   candidates "until someone hits the problem for real"; someone did, with
   measurements, so here is the answer and the reasoning.

   The case: a fleet's watchdog escalates a lapsed promise by re-declaring **the same
   id** on a short clock — `until = T`, then `T+15m`, then `T+30m` — because minting a
   fresh id per nudge leaves a permanent phantom promise behind for every rung. Against
   the v0.1.0 fold that ladder reports `until = T` forever, and an external observer
   scored a live promise overdue **32 minutes before the system that owned it did**. An
   observer that disagrees with the owner about *when* a deadline fell is publishing a
   different fact, not a second opinion on the same one.

   - **Not re-declare-with-a-later-`until`.** The first-declaration-wins guard exists
     precisely because a silent move is the problem; keeping it and adding an explicit
     event keeps both halves — silent moves stay impossible, honest ones become
     visible.
   - **Not supersede-with-lineage.** It re-imposes the cost the ladder was built to
     avoid: a routine three-step escalation manufactures three dead records plus one
     live one, and a fleet whose escalation runs through its promise store would litter
     its own ledger at escalation frequency. Any graph rendering then shows four nodes
     where one obligation exists.
   - **Amend, debtor-only.** Moving a horizon is a new act by the same party who spoke
     the promise. The creditor sees the move — attributed, timestamped, with every
     prior horizon still in the record — and can `assess` it, never edit it. An
     observer's view of someone else's deadline is an assessment; that is the same
     line §3 draws between arithmetic and judgment, and it is why an observer amend is
     deliberately not allowed in this version.

   What it buys is the property that motivated the report: with amends in the log, an
   outside observer folds the **same current horizon** as the system that owns the
   promise. The divergence disappears structurally instead of being reconciled after
   the fact. What stays open underneath it is §8.3 — whether a card is the right grain
   for `by` — since "the debtor" is only as sharp as the identity that names it.
3. **Identity granularity.** `by` is an AgentCard identity, so an obligation binds
   the card's subject and outlives any one session. Is a card the right grain, or
   do fleets need something finer?
4. **Multi-party promises.** `to` is one creditor. Is a promise to a group one
   record or N?
5. **Signing.** Assessments are attributed but not cryptographically signed.
   Where's the line between useful and ceremony?
   A timestamp's `source` labels whether pinki stamped it or a caller supplied it
   (§4). Neither label authenticates the timestamp or the actor. This does not
   settle the signing question.
6. **Is `expired` worth keeping?** It is Singh-correct and it may be a distinction
   nobody in practice needs.
