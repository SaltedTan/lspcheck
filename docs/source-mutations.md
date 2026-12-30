# Seeded source mutation and recovery

**Status:** Accepted, 2026-11-11; the questions it left open are settled under [Decisions](#decisions). Steps 1 to 3 of
the [implementation plan](#implementation-plan) are in place: the planner (`src/mutation.rs`), the profile's
`[mutation]` section, and the scenario, which judges M1 and M2. Step 4 is in place too: D1, D2, D6 and K1 are
[extended](#verdict-rules) to the scenario, and answers to the server's own requests are held to the
[written-bytes cap](#bounds). Step 5 is in place: the scenario settles, takes the [recovery probes'](#recovery)
baselines, polls them after each restoration and judges M3, with `expect` and `no_errors`. Step 6 is in place:
the first three failing or erroring cases are [run again alone](#step-6), and the report says whether each
reproduced. Step 7 is in place: the stock example profiles have `[mutation]` sections,
[measured](mutation-stock-servers.md) on the pinned servers, and the [matrix](../ci/stock-servers/README.md) runs a
mutation job per server against its `.mutation.verdicts`. The development build adds [step 8](#step-8),
opt-in minimisation for M1 and K1. The mutation flags are experimental and listed in `--help`.
See [how steps 3, 5 and 6 are built](#step-3) and the
[design status](design.md) for its place in the roadmap.

## Context

lspcheck's document checks open plain-text documents of its own. Most language servers ignore plain text, so on real
servers D1, D2 and D6 are usually `N/E`: the code that parses, analyses and answers about real source is never asked a
question whose answer lspcheck can judge. And nothing checks what a server does while its source is broken, which is
most of the time in an editor.

virgil-lsp has a harness for this, `test/protocol/source_mutations.py`: it edits real source with seeded, token-aware
mutations, sends requests after each edit, restores the clean source and checks the server recovers. Some of it is
generic and some only makes sense for Virgil:

| Generic: port it | Virgil-specific: leave it |
|---|---|
| Seeded plan, one RNG stream per case, identical bytes for the same seed and inputs | Repair seeds and their cursor variants; the observer file |
| Token-aware edits found by a lexer, no grammar | Virgil's token regex, keywords and malformed literals (`0i`, `0x`) |
| Edit families: delete, duplicate, swap, replace, truncate, brackets, strings, comments, line ends, non-ASCII, rename, bounded stress edits | Worker processes, compiler trap signatures, JVM exception tables, `KNOWN_WORKER_FAILURES` |
| Every request gets one reply; the server keeps serving | Exact clean-source answers (hover text, a definition's location, supertypes) |
| Request, case and run deadlines checked by every read, write and wait | The coverage manifest that fails a case on a new capability |
| Recovery once the source is clean again | The list of documented error codes per method |
| Replayable case records, bounded artifacts that keep a failure's evidence | `window/showMessage` matching against the server log |

Two things in the harness must not be ported. It sends positions in the middle of a surrogate pair on purpose; a
client must not, and a server that mishandles such a position would be judged on lspcheck's own violation. And its
recovery oracle knows what Virgil's clean source must answer; lspcheck can't.

## Decision

Add an opt-in `mutation` scenario, run only with `--mutate`. It opens seed files from the profile's workspace, records
how the server answers about the clean text, then runs a number of seeded cases. A case edits the open documents in one
to three steps, sends requests about the broken text after each step, restores the clean text and waits for the
server's answers to return to what they were. Then the scenario shuts the server down.

It adds three checks, all `POLICY`, because LSP doesn't say what a server must do with source that doesn't parse. The
protocol rules are judged by checks that already exist, which gain evidence from real source and from many versions.

### What is checked

M1 to M3 are listed in the [check catalogue](design.md#mutation).

Spec references, in the style of the catalogue: M1 and M3 rest on
[`textDocument/didChange`](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_didChange),
M2 on [`responseMessage`](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#responseMessage)
and [JSON-RPC 2.0 §5](https://www.jsonrpc.org/specification#response_object). That a request is answered at all is a
`MUST` of both; answering in a time lspcheck picks is not, so M2 is `POLICY`, like D4 and R3. Surviving broken source
and recovering from it are lspcheck's policy, not the specification's.

Existing checks keep being judged on the new scenario's evidence:

- **Cross-cutting, unchanged:** F1, F2, F8, J1, J2, J3 (the scenario's input is well formed), J5, J7, L9 and K2. Real
  servers send real results and diagnostics here, so K2 validates far more than in the other scenarios.
- **Extended to the mutated documents:** D1 (positions on character boundaries), D2 (diagnostics versions), D6
  (selection-range containment) and K1 (an advertised request isn't answered with MethodNotFound). Their rules don't
  depend on the text, only on knowing it, and lspcheck knows every version it sent. Each is judged per scenario, and
  the two verdicts combine as `fail` over `error` over `pass` over `not-exercised`
  over `skip`; the detail names the scenario and case. K1 takes its failure from the mutation scenario, and an
  `ERROR` when output lspcheck missed after the scenario's first K1 request could have held a MethodNotFound; an
  unanswered mutation request is M2's, so it never makes K1 `ERROR`.
- **Not extended:** D3 and D5 rest on documents built so that one specific mistake lands inside a character; a
  random edit can't make that diagnosis, so D1 judges those positions. D4, the C, L1 to L8 and R checks need their own
  scenarios.

Without `--mutate`, nothing above changes: the scenario doesn't run and M1 to M3 report `SKIP` (`mutation is off;
pass --mutate`), which doesn't affect the exit status ([catalogue](design.md#mutation)).
With `--mutate` and a seed file, the scenario runs when an M check, a cross-cutting check, or one of the checks it
extends is selected and not skipped by the profile.

### The scenario

1. Initialize with K1's client capabilities plus `window.workDoneProgress` and versioned `publishDiagnostics`. If the
   server doesn't ask for `didOpen`, or takes no changes (`textDocumentSync` absent or `0`), M1 to M3 are `SKIP`.
2. Open each seed file at version 1 with the profile's language id. The files stay as they are on disk: lspcheck never
   writes mutated text, and `didOpen` puts the document's content under client ownership, so the server must not read
   it from disk while it is open.
3. **Settle**: wait until no work-done progress the server began is unfinished and no `publishDiagnostics` or
   `$/progress` has arrived for 1 s, bounded by `settle_timeout`. A server that never settles is noted in the detail;
   the baseline's stability rule below still protects M3.
4. **Baseline**: send each recovery probe (below) about each seed document, then again each second, until two answers
   in a row are equal after projection, or `settle_timeout` ends. A probe with a stable answer is used; one that
   remains unusable or unstable, or isn't advertised, isn't, and the detail says why. See [step 5](#step-5) for retries
   and the absolute baseline deadline. Pushed diagnostics are a notification, never
   requested, and a lawful server may publish once per version: their baseline is the publishes labelled with version 1
   read before the first mutation. If there is at least one and all of them are equal after projection, the last is the
   baseline. Held only to `no_errors`, they need only agree that there is no Error: the last is the baseline even if
   they differ, and an Error in any of them is the `ERROR` of [step 5](#step-5). Otherwise, if they differ, or if none
   arrived, pushed diagnostics aren't used (and `no_errors` can only be established from a pull report).
   The evidence window from each document's `didOpen` to the first mutation's write is rechecked when judging M3
   and at session end. A skipped frame that spans the first mutation can invalidate that baseline later; dependent
   verdicts become `ERROR`, with the inspection loss named, while independent observed failures still stand.
   A publish labelled with version 1 read after the first mutation still describes the document's opened text, so it
   is held to the baseline too, when judging M3 and at session end, while the other seed documents have their opened
   texts as well: one read once lspcheck has begun writing a change to another seed document isn't held. A document's
   diagnostics may depend on the others (imports and the like), but its label names only its own text, and the
   server may still publish what it worked out from another document's changed text after that document's
   restoration was delivered, even after reading it, so no later window is known to be clean. With one seed
   document, or for a document whose fellow seeds are never changed, every such publish is held. If a held one
   differs after projection, or lspcheck may have missed one because it missed some of the server's output from the
   document's `didOpen` to the end of that window, that probe's outcomes become `ERROR` (an Error in it, under
   `no_errors`, contradicts the profile at baseline), and independent observed failures still stand.
5. **Cases**, in order, while the run's budget lasts. Case *k* has its own RNG streams, so it doesn't depend on the
   cases before it or on the server's timing. Each step applies one to three mutations to one document, sends them in
   one `didChange`, then sends the step's requests (default four) without waiting between them, and waits for each
   reply until its own deadline.
6. **Restore**: when a document still differs from its clean text, one `didChange` replaces its whole text at the next
   version: the full text for a server with full sync, and for incremental sync one change whose range covers the
   whole current document.
   Then lspcheck polls the stable probes, 250 ms apart and doubling to 2 s, until every probe recovers under
   [step 5's comparison rules](#step-5) or `recovery_timeout` ends. Each poll is a request like any other, judged by M2
   and the cross-cutting checks.
7. After the last case, `leave()`: `shutdown`, `exit`, and L9's scan.

### Mutations

**What the profile supplies.** The seed files (default: `[document]`'s file and language id), and optionally a lexicon
that says where tokens are. Without one, a default lexicon is used: identifiers are runs of Unicode letters, digits and
`_`; numbers are runs that start with an ASCII digit; whitespace and line ends are their own tokens; every other
character is a one-character punctuation token; the brackets are `()`, `[]` and `{}`. With a lexicon, line comments,
non-nesting block comments, strings with an escape character, extra identifier characters and keywords are recognised.
A string runs to its closing delimiter, across lines if need be; one never closed runs to the end of its line, and a
block comment never closed to the end of the document. Where several delimiters start at the same place, the longest
wins.

The lexicon only decides *where* to edit. No oracle depends on it, so a wrong lexicon makes the edits less pointed but
can't make a verdict wrong. That is why lspcheck can stay ignorant of the language.

**Operators.** Each picks its target with the case's RNG. If it finds nothing to change (including a `swap-tokens` swap
that leaves identical text), it inserts a token from the document's own tokens instead, and the record says so. If none
of the document's tokens fits the [growth bound](#bounds) (including an empty seed, or one a `truncate` emptied), the
fallback inserts the lexicon's first opening bracket, else `(`, at offset 0, so the plan stays a total function of the
seed. Planner tests cover an empty seed and mutations after a truncation to empty.

| Operator | Edit |
|---|---|
| `delete-tokens` | Delete 1 to 3 consecutive non-space tokens. |
| `duplicate-tokens` | Repeat 1 to 4 consecutive tokens after themselves. |
| `swap-tokens` | Swap two tokens of the same class (identifier, number, string). |
| `replace-token` | Replace a token with one drawn from the document's tokens, the brackets and the keywords. |
| `truncate` | Cut the document at a token boundary. |
| `delete-line`, `duplicate-line` | Delete or repeat one physical line, including its line end when present. |
| `unbalance-bracket` | Delete, duplicate or insert one bracket of a lexicon pair. |
| `open-string`, `open-comment` | Remove a string's or block comment's closing delimiter, or insert a lone opening one (needs a lexicon). |
| `insert-in-literal` | Insert characters from the fixed set below inside a string or comment, or else inside an identifier. |
| `unicode` | Insert one character of the fixed set at a token boundary. |
| `line-ends` | Make one line end, or every one, `\r\n` or a lone `\r`. |
| `rename` | Replace every occurrence of one identifier with another of the document's. |
| `fragment` | Insert one of the profile's `fragments` (malformed literals and the like) at a token boundary. |
| `nest`, `repeat-line` | Stress: nest a bracket pair deeply, or repeat a line many times, up to the room left (off by default). |
| `control` | Insert a C0 control character or U+0000 (off by default). |

The line operators find `\r\n`, `\n` and lone `\r` directly in the text, including inside multiline strings and block
comments. `duplicate-line` and `repeat-line` also copy a final line without a line end: each copy gets the document's
last line end, or `\n` if it has none, and is inserted before the original final line.

The fixed character set is `é` (2 bytes in UTF-8), `中` (3), `😀` and `𝔘` (4, a surrogate pair in UTF-16), a combining
acute, a ZWJ, U+00A0, U+200B, U+FEFF and U+10FFFF. Every inserted character is a Unicode scalar value. Invalid UTF-8 and
lone surrogates (`"\ud800"` in JSON) are never sent: LSP text is Unicode, and a server's reaction to text that isn't
would be judged on lspcheck's own violation.

No edit starts or ends between a `\r` and a `\n`. No position can name that point (a line's length excludes its end),
so such an edit could not be sent incrementally, and splitting the pair would change two line breaks at once.

**Sending edits.** lspcheck sends what the server's `textDocumentSync` kind asks for. For incremental sync, each mutation becomes one content change: the smallest range that differs (common prefix and
suffix, in characters), widened so that neither end falls between a `\r` and a `\n` in the text before or after the
change (changing `x\r\ny` to `x\ry` has a common prefix `x\r`, and deleting only the `\n` would start inside a CR LF;
widened, the change replaces `\r\n` with `\r`), counted in the negotiated encoding against the text left by the change before it, as the
specification orders them. lspcheck applies each change with `text::apply_change` and asserts the result is the planned
text, so a bug in its own range arithmetic stops the run as an internal error, never as a verdict. Full sync sends the
whole text. There is no option to send full text to a server that asked for incremental changes: LSP says that after
`didOpen` such a server receives only incremental updates, so a range-less change would be lspcheck's own violation.

**Determinism.** A case's edits come from SplitMix64 seeded by (seed, case index, `"edits"`), and its requests and
positions from a second stream seeded by (seed, case index, `"requests"`). Which methods the server advertises therefore
changes the requests but not the texts. The generator, the draw order and the operators are part of a mutation
`format` number recorded in the report and the transcript; a seed reproduces its plan under the same format. The plan
is a pure function, so it is unit tested directly, including a pinned golden case. No new dependency: SplitMix64 is a
few lines, and a crate's generator may change its stream between releases. Only the server's timing varies between
runs: how many recovery polls are sent, and what the server answers.

### Requests and positions

Each step sends `requests_per_step` requests, round robin over the advertised methods of K1's table that the profile's
`requests` allows (default: all of them), with a cursor that runs across cases so every method is exercised. Their
params are K1's. Positions are drawn from the current text: half inside an identifier, a tenth at the end of the
document, the rest at any character boundary, never inside a character and never between `\r` and `\n`, counted in
the negotiated encoding. `workspace/symbol` queries up to 64 characters of an identifier from the text, or an empty
string when there is none. Rename and formatting edits are never applied. The requests of one step are written back
to back and waited for together, each with its own deadline from when its write began.

### Recovery

A recovery probe is a request whose answer depends only on a document's text, compared after a projection that keeps
what describes the text and drops what may lawfully vary:

| Probe | Kept | Dropped |
|---|---|---|
| `textDocument/documentSymbol` | name, kind, ranges, children; for `SymbolInformation`, the range and container name | `detail`, `tags`, `deprecated`, `data` |
| `textDocument/foldingRange` | start and end lines and characters, kind | `collapsedText` |
| `textDocument/diagnostic` (a full report) | each item's range, severity, code, source | `message`, `data`, `relatedInformation`, `codeDescription`, `tags`, `resultId` |
| `publishDiagnostics` labelled with a version | the same per diagnostic | the same |

Every array of the projection compares as a multiset, recursively (a symbol's `children` too), because servers may
order them by hash; each element is projected before the comparison. `semanticTokens` is left out for now: its
`data` is long, and a legend change between answers would need decoding. Unlabelled `publishDiagnostics` aren't used:
lspcheck can't tell which text they describe. The profile's `recovery.probes` may narrow the list.

A case has **recovered** when every stable probe of every seed document satisfies [step 5's comparison rules](#step-5)
after restoration. Those rules cover `no_errors`, pushed diagnostics and generated edits that restore the clean text.
lspcheck can observe that without knowing the language. It cannot decide:

- whether the baseline was right: the clean answer might already be wrong;
- whether an answer that never returns to baseline is a fault. A server's answers can legitimately depend on state
  outside the text: an index that finished loading after the baseline, a cache, a project-wide analysis. Only someone
  who knows the server can say its answers for this seed are fixed;
- whether a slow server would have recovered after the bound.

So a recovery not seen within the bound is `ERROR`, not `FAIL`, unless the profile states an expectation. Two can be
stated in `[mutation.recovery]`:

- `expect = "baseline"`: the server's answers about the clean seed are fixed, and return to them within
  `recovery_timeout` of the restoration (the profile's own policy deadline). Differing answers before the last are
  lawful (a server catching up). A polled probe that hasn't recovered when `recovery_timeout` ends gets one more
  request, the **terminal probe**, written after the deadline; M3 fails when its answer differs from the stable
  baseline. Judging the answer to a request sent after the deadline, not the last poll before it, keeps the verdict
  independent of lspcheck's poll interval: a server that recovered at 19.8 s of 20 answers the terminal probe with the
  baseline, whenever the last poll was. For pushed diagnostics, [step 5's publish rule](#step-5) determines whether
  recovery was seen.
- `no_errors = true`: the seed has no Error-severity diagnostics. It must hold at baseline (pushed diagnostics labelled
  1, or a pull report); if it doesn't, M3 is `ERROR` ("the profile and the server disagree before any mutation"),
  since lspcheck can't tell which is wrong. After restoration, a pulled report is judged by its terminal probe, as
  above. Pushed diagnostics aren't sampled: lspcheck reads every publish as it arrives, so the last publish labelled
  with the restored version and read by the end of `recovery_timeout` is the server's own final word within the
  profile's deadline; if it includes an error, M3 fails. No publish labelled with the restored version by then is
  `ERROR`, not a failure: LSP doesn't require a server to publish for every version.

A failure needs a deciding answer about the restored text that contradicts an expectation the server confirmed before
the mutations. It also needs complete evidence: the terminal probe delivered and answered (for pushed
diagnostics, the whole bound read), and nothing missed in lspcheck's reading of the server's output (a skipped or
cut-short frame) between the deciding answer and its end (for a pull, from the terminal probe's write to its answer;
for a push, from that publish to the end of the bound). A pushed-diagnostics verdict also needs every publish labelled
with version 1 since the document's `didOpen`, up to the first change to another seed document (step 4), to match the
baseline after projection (held only to `no_errors`, to have no Error; see [step 5](#step-5)), and nothing missed in
the server's output from that `didOpen` to the session's end, or to that change. Anything less, including polling
stopped early by lspcheck's poll budget or a terminal probe left unanswered, makes M3 `ERROR` for that case, with what
was missing named. That is seen evidence, which is what `FAIL` needs. Without a stated expectation, the same
observation is reported as `ERROR` with the difference shown, and the profile's author decides. A differing deciding
publish labelled with version 1, for a document whose text never changed, is `ERROR` too ([step 5](#step-5)).

### Verdict rules

Every verdict follows the [rules that keep verdicts trustworthy](../AGENTS.md#rules-that-keep-verdicts-trustworthy).
`FAIL` needs something lspcheck saw; lspcheck's budgets never make a `FAIL`; a request lspcheck couldn't deliver is
`ERROR`; every `PASS` and `N/E` that relied on nothing being missed in a window goes through `report_judged` and the
end-of-scenario recheck, and every missing reply through `fail_absent_between`.
The [answer-cap rules](#bounds) qualify M1 and M2's verdicts when lspcheck withholds an automatic answer or stops a
step because earlier answers used its room.

**M1.**
- *skip:* `--mutate` not given, no seed file, no `didOpen`, or no change sync.
- *fail:* the process exited, or lspcheck read end of file on its stdout, once the first mutation's `didChange` was
  fully written and before lspcheck sent `shutdown`. Only an exit or an end of file lspcheck saw counts: today's session API reports
  both end of file and lspcheck stopping its own reading (output over `--max-output-mib`) as `Recv::Closed`, so it must
  tell the two apart first, and stopped inspection makes M1 `ERROR`, never `FAIL`. The detail gives the exit status, the case and step, its operators and their offsets. After a write
  lspcheck couldn't finish, it waits up to `--exit-timeout` for an exit and checks for closed output before judging.
- *error:* the server exited or closed output before the first mutation was fully written (during settle or baseline,
  which says nothing about broken source); the first mutation write failed; `initialize` failed; a later `didChange`
  couldn't be delivered and neither an exit nor closed output was seen.
- *not-exercised:* no mutation was sent, for example because the remaining run budget couldn't admit a case.
- *pass:* otherwise, with the number of cases and versions sent.

**M2.** Judges every delivered request of the scenario after the first mutation: the step requests and the recovery
polls.
- *fail:* a delivered request had no response by its deadline (`--timeout` from when its write began). Each goes
  through `fail_absent_between`, so missed evidence in every such request's window makes it `ERROR`. When only some
  windows missed evidence it stays `FAIL`, and the detail names and counts only the requests whose waits lspcheck read
  in full, then says how many others may have been answered unseen, and why. A request still pending when the server
  exited is M1's, not M2's.
- *error:* a request couldn't be delivered; or a request's wait was cut short by a budget of lspcheck's (see Bounds),
  which can only happen when lspcheck itself is slow.
- *not-exercised:* no request was delivered after a mutation.
- *pass:* every delivered request got a response. Any error is an answer, including ContentModified (-32801),
  ServerCancelled (-32802) and RequestFailed (-32803); the detail counts them by code.

**M3.**

A fully evidenced failure takes precedence over errors in other cases or probes.

- *skip:* as M1.
- *not-exercised:* no probe had a stable baseline (each one's reason is listed), or no case reached its restoration
  and no error below applies.
- *fail:* only as stated above, with `expect` or `no_errors`. The detail names the case, the probe, the first
  difference after projection (a path and both values, shortened like K2's) and how long lspcheck polled. Unlike a
  position inside a character, this failure rests on nothing having superseded the last answer, so missed evidence
  after it, or polling stopped by the poll budget before the bound, makes it `ERROR`, never `FAIL`.
  The final session recheck removes failures with incomplete evidence before selecting the description and counting
  the remaining failures; if none remain, the verdict becomes `ERROR`.
- *error:* without a stated expectation, a probe didn't return to its baseline within `recovery_timeout`
  ("not seen to recover within 20 s; lspcheck's bound, not a protocol rule: set `[mutation.recovery].expect` if the
  answers are fixed"); with a stable probe, a stop during a case (an exit, closed output, an undeliverable write or
  the written-bytes cap) left its recovery unjudged; a stated expectation was contradicted at baseline; malformed
  diagnostic evidence arrived during recovery; a publish labelled with version 1 since `didOpen`, and before a change
  to another seed document, differed from a pushed baseline (held only to `no_errors`, had an Error), or lspcheck
  missed some of the server's output in that window, which makes that probe's outcomes `ERROR` whether they failed or
  recovered; the last publish of a seed document whose text never changed, labelled with version 1 and read after a
  change to another seed document, differed from its baseline (held only to `no_errors`, had an Error; see
  [step 5](#step-5)); or nothing failed but evidence was missed in a recovery window.
  Stop state is refreshed after draining recovery output and after the terminal probes, including when no terminal
  request was needed. Earlier completed cases' observed failures still stand.
- *pass:* every case that reached restoration recovered, and each pushed baseline held as above, to the session's
  end. The detail gives the cases, the probes used and the slowest recovery time.

**Extended checks.** In the mutation scenario, D1 judges positions about the seed documents from their `didOpen`
until lspcheck stops waiting for `shutdown`'s reply (or its write fails), with
[D1's candidate rule](design.md#documents-and-positions).
lspcheck keeps the last 64 text snapshots of each document. A position whose candidate texts reach further back isn't judged
and is counted, so retained text stays bounded and no position is judged against a text lspcheck no longer has.
D2 judges every labelled publish against the versions sent before it was read, once lspcheck knows the server had
read the document's `didOpen` ([D2's rule](design.md#documents-and-positions)); D6 every `selectionRange` reply; K1
every MethodNotFound to an advertised request about a seed document (so not `workspace/symbol`), read at any time
after the request was sent, including during cleanup's final stdout drain, except one the server may have withdrawn
before the first such answer was read: lspcheck had read a registration or unregistration for its registration
method, or the client could register it dynamically and lspcheck missed output since the initialize answer (as in
K1's own [scenario](design.md#capabilities-and-robustness)). lspcheck judges positions and selection
ranges as it goes, before recording each version it sends,
so a text is dropped only after everything read while it was kept has been judged against it; what may refer to a
dropped text is counted in the detail (`that may refer to a version older than the 64 whose texts lspcheck keeps,
not judged`). A request left unanswered or undelivered is M1's or M2's: it makes none of the four `ERROR`, though
missed evidence in that window can make D1, D2 or D6 `ERROR`, as in their own scenarios. D1 and D2 are
judged once a seed document was opened, D6 once a `selectionRange` was sent, and K1 only when it fails, missed
output after its first request could have held a MethodNotFound, or it is `N/E` with a note naming the methods it
didn't judge and why; the scenario
contributes nothing to them when it stops before opening a document. In the combined detail, each scenario's part
starts with its verdict and name (`FAIL in the mutation scenario: …; PASS in the documents scenario: …`), the
winning one first, and each position, publish or reply the mutation scenario names says its case: a reply its
request's, a publish the case in progress when it was read.

Two existing judges take care in the mutation scenario, which sends many versions and evicts old texts:

- **D6** follows the shared [selection-range rules](design.md#documents-and-positions). In the mutation scenario,
  a reply whose candidates include an evicted text has its containment left unjudged, and counted; its entry count
  is still judged, since one entry per position doesn't depend on the text.
- **D2** retains every version number sent, with when lspcheck began writing it, for the whole session
  (`OpenDoc::sent`, at most `cases × (steps + 1) + 1` per document). Evicting a text snapshot leaves that history
  intact, so a lawful publish labelled with an old version still passes.

### Profile schema

`[mutation]` is validated with the rest of the profile (`deny_unknown_fields`, errors name the key, exit status 2),
before any server starts. It is inert without `--mutate`, so a profile can carry it without changing default runs.

```toml
[mutation]
files = ["main.lua"]           # seed files the workspace provides; default: [document].path
language_id = "lua"            # their didOpen language id; default: [document].language_id
seed = 20261109                # default: chosen at random and reported
cases = 20                     # default 20, at most 1000
steps = 3                      # most steps per case, 1 to 3
operators = ["delete-tokens", "unbalance-bracket", "open-string", "unicode", "line-ends", "rename"]  # default: all but nest, repeat-line, control
fragments = ["0x", "1e", "..."]                  # for the fragment operator
requests = ["textDocument/documentSymbol", "textDocument/hover", "textDocument/completion"]  # default: K1's advertised methods
requests_per_step = 4          # at most 16
max_document_kib = 64          # per document, seed included; at most 1024
run_timeout = "1h"             # at most "4h"

[mutation.lexicon]             # optional; see Mutations for the default
line_comments = ["--"]
block_comments = [["--[[", "]]"]]
strings = [{ open = '"', close = '"', escape = '\' }, { open = "'", close = "'", escape = '\' }, { open = "[[", close = "]]" }]
identifier_chars = "_"
brackets = ["()", "[]", "{}"]
keywords = ["local", "function", "end", "return", "if", "then", "else"]

[mutation.recovery]
probes = ["textDocument/documentSymbol", "publishDiagnostics"]   # default: every advertised probe
settle_timeout = "30s"         # default: the startup timeout, at most "5m"
recovery_timeout = "20s"       # default: twice the request timeout
expect = "observe"             # or "baseline"
no_errors = true               # default false
```

That example mutates `main.lua`; [`lua-language-server.toml`](../examples/profiles/lua-language-server.toml) uses a
lexicon like it and the defaults for the rest.
Validation refuses: a seed file the workspace doesn't provide or that isn't UTF-8; a seed larger than
`max_document_kib`; no seed file and no `[document]`; an unknown operator, probe or method; a `requests` method that
isn't in K1's table; `steps`, `cases` or `requests_per_step` out of range; an empty delimiter; a bracket entry that
isn't two characters; a delimiter or identifier character that is a line end; `expect` other than the two values.
It also refuses: an empty list where one is given (`files`, `operators`, `requests`, `recovery.probes`), an entry
listed twice in any of them, `max_document_kib` outside 1 to 1024, a negative `seed`, a `run_timeout` over `"4h"`
or `settle_timeout` over `"5m"`, an empty fragment or one longer than the growth bound (1 KiB), an empty keyword, a
string escape that isn't one character, and seed files without a language id (`language_id`, else `[document]`'s).
A lexicon key left out keeps the default lexicon's value, so `keywords = [...]` alone adds keywords to the default;
a key that is given replaces the default's value, so `identifier_chars = "-"` drops `_` (write `"-_"` to keep it).
`requests` are asked in K1's order whatever the profile's. Durations use the [profile syntax](profiles.md#field-reference).
A seed chosen at random is below 2^53, so it survives any JSON reader and fits a TOML integer.

`--mutation-seed N` and `--mutation-cases N` require `--mutate` and override the profile's values. `--mutate` resolves
the `[mutation]` settings; with a `[document]` but no `[mutation]`, it selects that file with the default lexicon and
defaults (its size is checked against the default 64 KiB then, not when the profile is read). With no seed file it
resolves an empty seed list and M1 to M3 report `SKIP` ("no seed file").

### Bounds

| Bound | Default | Cap | When it is reached |
|---|---|---|---|
| Per request | `--timeout` from when its write began | — | the request is unanswered (M2) |
| Per case | `(steps + 1) × (1 + requests_per_step) × --timeout` (every write and every reply of the steps, each with its own deadline) `+ documents × --timeout` (the restoration's writes) `+ recovery_timeout + documents × probes × 4 × --timeout` (the writes and replies of a poll begun just before `recovery_timeout` ends, and of each terminal probe) `+ 5 s` | — | no further step starts; the restoration is always sent |
| Per run | `run_timeout`, 1 h | 4 h | no new case starts; the detail says how many ran |
| Settle and baseline | `settle_timeout` | 5 min | proceed; unstable probes aren't used |
| Cases | 20 | 1000 | usage error above the cap |
| Mutations per step; steps per case | 1 to 3; `steps` | 3; 3 | — |
| Growth per mutation (bytes inserted beyond those removed) | 1 KiB; stress operators the room left | 16 KiB | the operator inserts less |
| Document size | `max_document_kib`, 64 | 1024 | the operator is redrawn, `truncate` after six tries |
| Requests per step; recovery polls per case | 4; 40 | 16; 40 | polling stops; a differing terminal answer gives M3 `ERROR` even with an expectation |
| Text snapshots kept per document | 64 | 64 | see [extended checks](#verdict-rules) for judging evicted candidates and retaining version history |
| Bytes written to the server | 64 MiB | 256 MiB | no new case starts unless its worst case fits (below) |

In the case budget, `probes` counts only request probes: pushed diagnostics need no terminal request. Before the
server starts, an omitted `recovery.probes` counts all three request probes, regardless of what it may advertise.

A case starts only when the run has at least the case budget left, so the run deadline never cuts a case short, and a
request's own deadline is never shortened by a budget except when lspcheck itself overran. The case budget counts
every delivery as taking its full write deadline, so a server slow to read (backpressure) uses up deadlines the budget
already reserved, not the run's. The budget is a worst case: with the example profiles' 30 s request timeout it is
over ten minutes per case, though a case usually takes seconds, which is why `run_timeout` defaults to an hour. A
configuration whose case budget exceeds `run_timeout` is a usage error naming both (exit status 2), checked under
`--mutate` when there is a seed file, before the server starts, so a run never silently admits no case. One that
leaves less than a minute beyond the case budget starts cases only in the run's first seconds, so a slow machine may
run fewer cases than asked with every verdict passing (with no time left beyond it, even the first case may not
start); `--mutate` then prints a warning to stderr just before the mutation scenario starts, naming both, and the
run, its report and its exit status are unchanged. A test checks the stock example profiles' `[mutation]` sections
against both.

If a case's budget runs out anyway, no further step starts, but the restoration is still sent, with its own write
deadline; if it can't be delivered, the scenario ends there (`ERROR` for M3 and the cases not run), so no case ever
starts on a document lspcheck couldn't restore.

The written-bytes bound is a cap, not a threshold: everything lspcheck writes in the scenario counts (the seed
`didOpen`s, baseline probes, every `didChange`, request, poll and answer to a server request, and `shutdown` and
`exit`), and before a case starts lspcheck reserves its worst case: the case's `didChange` notifications at their
exact serialized size, which the plan fixes before the case starts (a step's notification can carry three changes,
each up to a whole document), plus, computed from the caps, its requests, the restoration, the most polls and the
terminal probes, and the shutdown allowance. A case whose worst case doesn't fit doesn't start. Server output stays under
`--max-output-mib` and `--max-frame-mib`; missing what they exclude makes waits inconclusive as everywhere else. With
the bytes written capped, a transcript holds at most that plus what the server wrote. None of these bounds is a
protocol rule: reaching one gives `ERROR` or `N/E` with the bound named, or just a smaller run, never `FAIL`.

The session enforces the cap on answers in its send path. Before it writes an automatic answer, it checks the
answer's serialized size against what the cap leaves beside the current reserve: during startup, the startup messages
and shutdown; during a case, the case's restoration and shutdown; otherwise, shutdown. Startup keeps the full
`initialize` request reserved even while waiting for its reply. An answer that doesn't fit isn't written, and the
transcript says why. A server left waiting may lawfully hold back what it would send, so lspcheck's
inspection counts as incomplete from when that request was read: no reply missing since then fails, and an exit or end
of output first seen after the answer was withheld makes M1 `ERROR`. The scenario then starts no further step or case
(a step whose own `didChange` or request no longer fits beside the reserve, because answers used its room, stops it
the same way), sends the current case's restoration and shutdown, and `mutation.stopped` says that answers to the
server's requests reached the cap. When the run stops early this way, M1 and M2 can still fail on what lspcheck saw,
but not pass: the cases not run make them `ERROR`. An answer withheld after M1 and M2 are judged, while waiting for the
reply to shutdown, changes neither: their windows end before shutdown. The transcript notes it. M3 likewise can fail
on the cases it judged, but not pass: a cap stop makes it `ERROR`.

### Reports, transcripts and reproduction

The JSON report gains a top-level `"mutation"`: `null` when the scenario didn't run, or the seed, the format, the
cases planned and run, and why the run stopped early, if it did. The terminal header adds
`— mutation seed 20261109, 20 cases`. The schema id is unchanged, as when `"profile"` was added.

A server may report a contained crash only as a message, which is lawful and judged by nothing, so the summary
also counts the server's Error (type 1) and Warning (type 2) messages: `"messages": {"errors": 1, "warnings": 0,
"first": [{"case": 3, "type": "error", "method": "window/showMessage", "message": "…"}]}`, always present. It counts
every `window/showMessage`, `window/logMessage` and `window/showMessageRequest` of either type read in the main run
from the first mutation's `didChange` until lspcheck begins shutting the server down (or, for a run that stops
without doing so, until its cleanup), and keeps the first three,
each message cut to 200 characters (a crash dump can be megabytes, and the Markdown report often goes into a
size-limited CI summary). Only `type` and `message` are read: a message without an integer `type` or a string
`message` isn't counted, and K2 judges the rest of its params. A message in a frame lspcheck skipped (larger than
`--max-frame-mib`) isn't seen, so isn't counted. `case` is the case under way when the message was read, so one read
during a case's restoration or recovery is that case's; the isolated runs aren't counted. When there is at least one,
the terminal report adds `server messages: 1 error during mutation (first, case 3, window/showMessage: "…")` below
its header,
quoting each kept message, and the Markdown summary adds the same line above its counts. No verdict depends on
them.

The scenario's transcript, `mutation.jsonl`, is an ordinary session transcript, so `lspcheck replay mutation.jsonl --
SERVER` replays it as it is: the workspace line recreates the seed files, and every `didChange`, request and poll is
re-sent byte for byte. Before each case lspcheck records a meta line, `{"dir":"meta","mutation":{"format":1,"seed":…,
"case":17,"steps":[{"document":"main.lua","version":5,"edits":[{"operator":"open-string","offset":40,"removed":1,
"inserted":"","sha256":…}]}]}}`, with offsets and lengths in UTF-8 bytes of the text before the edit; replay ignores
meta lines it doesn't know, so no change to replay is needed.
Each edit records the SHA-256 of its inserted text, with `fallback: true` when its operator found nothing to change.
Inserted text up to 64 characters is recorded in `inserted`; longer text uses its UTF-8 byte count in `inserted_bytes`
and its first 64 characters in `inserted_prefix`. The full text is in the recorded `didChange`.

A whole session can be long, so [step 6](#step-6) adds **isolation**: after the run, for each of the first three failing
or erroring cases, lspcheck runs that case alone in a fresh session (open, settle, baseline, the case's steps, restore,
probe), from the same seed, and writes `mutation-case-17.jsonl`. The report says whether the failure reproduced. An
isolation run judges nothing, like `replay`: the verdicts come from the main run alone, so they can't depend on
whether a flaky reproduction worked.

To try to shorten one isolated failure, add `--minimize` to `--mutate` in the development build.
With `--transcripts DIR`, a confirmed reduction gets its own replayable recording in that directory.
See [step 8](#step-8) for the matching rules and limits.

### Stand-in faults and tests

The stand-in gains bracket tracking: it counts unmatched `()[]{}` in each open document, publishes a diagnostic per
unmatched bracket, and answers `documentSymbol` from its words as now. A test profile in `tests/fixtures/` holds a
seed with brackets, strings, a comment and non-ASCII text, and uses only `unbalance-bracket` with a fixed seed, so every
case breaks the balance and restoring it repairs it. The faults react to the text, never to time, so no test depends on
a window. Lawful faults count replies, not milliseconds. Two hold one reply for 4 s, longer than their test's
3 s `recovery_timeout`: a delay only makes it later, so lspcheck always reads it after the deadline. Their tests
also need lspcheck to have written that first poll before the deadline; a run whose transcript shows it didn't (the
runner stalled for 3 s) tests something else, and is repeated.

| Fault | Effect | Test |
|---|---|---|
| `exit-on-unbalanced` | exit when a document's brackets become unbalanced | M1 fails |
| `flood-while-unbalanced` | lawful: after a change leaves brackets unbalanced, write 2 MiB of log messages, and keep serving | With `--max-output-mib 1`, M1 `ERROR` (inspection stopped), never `FAIL` |
| `configure-while-unbalanced` | lawful: after a change leaves brackets unbalanced, ask `workspace/configuration` for 100 items of section `big`, and keep serving without waiting for the answer | With a large `[client.configuration].big`, the answers reach the 64 MiB written-bytes cap: M1 and M2 `ERROR`, nothing fails, and restoration and `shutdown` are still sent |
| `configure-on-shutdown` | before the `shutdown` reply, ask `workspace/configuration` for 256 items of section `big` | M1 and M2 pass: the withheld answer changes no M verdict, and `exit` follows `shutdown` |
| `close-output-mid-restoration` | Unix only: partway through reading a large document's restoration, send 20,000 requests and close stdout, then read nothing more after it | M1 `ERROR` (the end of output is queued behind requests lspcheck can't answer before shutdown), never `PASS` |
| `late-wrong-count` | answer one `selectionRange` with `[]` after more than 64 later versions | D6 fails from the mutation scenario, on the entry count alone (M2 fails too, as for `selection-from-later-text`) |
| `recover-before-deadline` | lawful: after restoration, answer the first `documentSymbol` request with `[]` 4 s late, then with the baseline | nothing fails with `expect = "baseline"` and a 3 s `recovery_timeout`: the terminal probe, written after the deadline, sees the baseline |
| `ignore-while-unbalanced` | don't answer requests about a document while it is unbalanced | M2 fails; only the first three of its four failing cases are [isolated](#step-6) |
| `ignore-while-extra-square-bracket` | don't answer requests about a document with more `[` than `]` (in the fixture, case 3 alone) | M2 fails; case 3 is isolated and reproduced; with too little of `run_timeout` left it isn't run, and the verdicts are the same |
| `mutation-error-message` | lawful: on the session's fourth `didChange` (case 1's first step), show an Error message and log a Warning, and log a Warning before answering initialize and on shutdown | every verdict is the clean run's; `"mutation"."messages"` counts 1 error and 1 warning, both in case 1 (the other two Warnings aren't counted) |
| `ignore-after-fourth-change` | don't answer requests read after the session's fourth `didChange` and before its fifth (case 1's first step) | M2 fails; case 1 is isolated and not reproduced, and M2 still fails |
| `oversized-after-first-change` | answer the first request answered after the first `didChange` with an error padded past 2 MiB | with `--max-frame-mib 1` and `ignore-while-extra-square-bracket`, case 0's trouble is `M2 ERROR`; case 3, with `M2 FAIL`, is isolated first |
| `stuck-after-unbalanced` | once a document was unbalanced, answer its `documentSymbol` with `[]` forever | M3 `ERROR` without `expect`; fails with `expect = "baseline"` |
| `recovery-in-skipped-frame` | after restoration, answer the first poll with `[]`, then send the recovered answer in a frame larger than `--max-frame-mib` | M3 `ERROR` with `expect = "baseline"`, never `FAIL`; case 0's troubles, main and alone, are `M2 ERROR` and `M3 ERROR` |
| `exit-during-terminal-probes` | after restoration, answer `documentSymbol` and `foldingRange` with `[]`, the first `documentSymbol` 4 s late, and exit on reading the second `foldingRange`, a terminal probe | M1 fails; M3 `ERROR`, never `FAIL`, though the terminal `documentSymbol` differs |
| `late-warning-in-skipped-frame` | lawful: on open, publish the diagnostics again with a Warning added, in a frame larger than `--max-frame-mib`, and keep the Warning | with `expect = "baseline"` and pushed diagnostics as the only probe, M3 `N/E`, never `FAIL`, whether that frame is read (the publishes differ) or skipped (one may have been missed) |
| `second-baseline-warning` | lawful: as `late-warning-in-skipped-frame`, with the second publish in a frame of its usual size | with `no_errors = true` and pushed diagnostics as the only probe, nothing fails and M3 passes; with `expect = "baseline"` added, M3 `N/E` (the publishes differ) |
| `late-baseline-warning` | lawful: on reading the first `didChange`, before applying it, publish version 1's diagnostics with a Warning added, and keep the Warning | with `expect = "baseline"` and pushed diagnostics as the only probe, nothing fails; M3 `ERROR`, naming the publish labelled with version 1 read after the first mutation |
| `late-baseline-error` | lawful: as `late-baseline-warning`, with an Error | with `no_errors = true` and pushed diagnostics as the only probe, nothing fails; M3 `ERROR`: the profile and the server disagree at baseline |
| `late-baseline-in-skipped-frame` | lawful: as `late-baseline-warning`, with the late publish in a frame larger than `--max-frame-mib` | with `expect = "baseline"`, pushed diagnostics as the only probe and that frame skipped, M3 `ERROR`, never `FAIL`, naming the publish lspcheck may have missed |
| `late-baseline-on-version-jump` | lawful: as `late-baseline-warning`, on a `didChange` more than one version on, which only an isolated case sends | with `warning-after-unbalanced`, `expect = "baseline"` and pushed diagnostics, M3 fails; case 0 alone reproduces, and case 1 alone has no stable baseline, so `reproduced` is `null`, not `false` |
| `errors-after-unbalanced` | once unbalanced, publish an Error diagnostic forever | M3 fails with `no_errors = true` |
| `cross-file-diagnostics` | lawful: while another open document is unbalanced, add an Error to a document's diagnostics, and on each `didChange` publish every other open document again at its own version | with a second seed file, `expect = "baseline"` and pushed diagnostics as the only probe, M3 passes: the other file's publishes at version 1 during a case aren't held to its baseline |
| `cross-file-errors-after-unbalanced` | as `cross-file-diagnostics`, but keep the Error once another document was unbalanced | in the same setup with two cases, M3 fails: in case 1, which changes both files, `main.lua` doesn't return to its baseline at its restored version. In case 0, `other.lua`'s text never changed, so its Error, labelled with version 1, is `ERROR` |
| `cross-file-publishes-when-restored` | with a cross-file fault, publish the other documents again only on a `didChange` that leaves every document at its opened text | with `cross-file-errors-after-unbalanced` and one case, M3 `ERROR`, not `PASS`: the clean publish of `other.lua` read before the restoration doesn't show it recovered, and its later Error is labelled with version 1 |
| `late-baseline-warning-elsewhere` | lawful: on reading a `didChange`, publish each other document still at version 1 again with a Warning added, and keep the Warning | with a second seed file, `expect = "baseline"`, pushed diagnostics as the only probe and one case, M3 `ERROR`, never `FAIL`: a late baseline of `other.lua` can't be told from diagnostics that depend on `main.lua` |
| `workspace-scan-diagnostics` | lawful: on `initialized`, before reading any `didOpen`, publish diagnostics labelled with version 0 for the workspace's files and the documents scenario's | nothing fails; D2 passes in both scenarios, counting those publishes as ones that may predate the `didOpen` |
| `warning-after-unbalanced` | once unbalanced, publish an extra Warning forever | M3 fails with `expect = "baseline"` and pushed diagnostics as the only probe; passes with `no_errors = true` alone |
| `malformed-recovery-diagnostics` | once unbalanced, publish `null` instead of a diagnostics array | M3 `ERROR`, including with `no_errors = true` |
| `malformed-baseline-diagnostics` | publish `null` instead of a diagnostics array at version 1 | pushed diagnostics unused; M3 `N/E` when they are the only probe |
| `method-not-found-while-unbalanced` | answer advertised requests with -32601 while unbalanced | K1 fails from the mutation scenario |
| `selection-from-later-text` | lawful: hold one `selectionRange` until a later change leaves its position past the end of its line, then answer from that text | D6 passes (M2 fails: the reply is necessarily later than `--timeout`, since the next version is sent only after the request's wait) |
| `selection-from-changed-text` | lawful: as `selection-from-later-text`, for the first `selectionRange` about any document | with `utf8-encoding`, D6 passes in the documents scenario, whose version 42 leaves `name`'s end past its line (K1 `ERROR`: its own `selectionRange` is never answered) |
| `old-version-diagnostics` | lawful: 65 versions after a document's first change, publish that change's diagnostics again, labelled with its version | D2 passes; D1 counts the positions as not judged |
| `codepoint-positions-after-change` (exists) | count positions in code points after a change | D1 fails from the mutation scenario (with `unicode`) |
| `diagnostics-own-version` (exists) | label diagnostics with its own counter | D2 fails from the mutation scenario (with two seed files, so the counter runs ahead of each) |
| `slow-recovery` | lawful: answer the first three `documentSymbol` after restoration with `[]` | nothing fails; M3 passes |
| `reworded-diagnostics` | lawful: put a counter in every diagnostic message | nothing fails |
| `no-diagnostics` (exists) | lawful: never publish diagnostics | nothing fails; pushed diagnostics unused |
| `content-modified-while-unbalanced` | lawful: answer requests with -32801 while unbalanced | nothing fails; M2 passes |
| `shuffled-symbols` | lawful: return symbols, and each symbol's children, in a different order each time, with a changing `detail` | nothing fails |
| `unstable-symbols` | lawful: add a symbol named by a counter to every answer | M3 `N/E`, never `FAIL` |

The clean stand-in passes M1 to M3 and every extended check. Unit tests cover the planner: the same seed gives the same
plan bytes; a pinned golden case; no edit inside a character or a CRLF; sizes within the caps; incremental changes that
`apply_change` turns into the planned text in all three encodings, over many seeds; the default and a given lexicon;
every profile validation error; line-end changes CR LF → CR, CR → CR LF, LF → CR LF and CR LF → LF, whose
minimal diffs would split a CR LF without the widening. Each regression test is run against the commit before its fix, as AGENTS.md asks.

### Stock servers

The matrix has two jobs per server: the default one, and a mutation one that runs the same example profile, with its
`[mutation]` section, with `--mutate --mutation-seed 20261115 --mutation-cases 10` (both pinned in the workflow's
`env`, so every server runs the same plan), compared against `<server>.mutation.verdicts`. The two files are compared
separately. Default runs and their `.verdicts` files gain only the [disabled-mutation `SKIP`s](#what-is-checked).

Mutation brings timing into play, and the README's rule still holds: alternatives are only for races in the server
itself. Known risks:

- **Background loading.** rust-analyzer loads the sysroot and gopls the module graph after `initialize`. A baseline
  taken mid-load is unstable (the probe isn't used) or, worse, stable but early. Settling on work-done progress is the
  defence; if a server reports no progress, a longer `settle_timeout` in its profile, never an alternative verdict.
- **Stale diagnostics.** lua-language-server sometimes labels the previous text's diagnostics with the new version
  (its `D1 fail|pass` and `D3 fail|pass` lines). With dozens of versions this is likelier, and the same race can fail
  the extended D1 or, after a restoration, M3. That is a server race, allowed as an alternative only once a transcript
  shows it.
- **Slow answers on broken source.** M2 fails on a reply later than `--timeout`. The profiles' 30 s keeps that rare;
  a server that sometimes answers in 31 s is a server race, recorded with its transcript.
- **lspcheck's own timing.** The recovery poll interval and the settle quiet period are lspcheck's choices. A verdict
  that flips because of them is a bug in lspcheck, fixed there, not listed.

Run each server's job a few times before recording, as the README asks. The profiles' first measurement, with what
each verdict rests on, is in [mutation-stock-servers.md](mutation-stock-servers.md). The workflow change is the
maintainer's to merge, and any finding about these servers stays in this repository unless the maintainer decides
otherwise.

## Consequences

- Real source supplies evidence for D1, D2 and D6; K2 also sees replies and diagnostics across many mutated versions.
- A `--mutate` run takes minutes, not seconds; it is opt-in, and default runs are unchanged except for three `SKIP`
  lines, in the terminal, JSON, JUnit and Markdown reports.
- M3's `ERROR` for a recovery not seen makes a `--mutate` run exit 2 until the profile states an expectation or
  skips M3. That is deliberate: lspcheck doesn't know, and says so.
- The planner's generator and draw order become a format lspcheck must version: changing them changes what a seed
  means, so the format number goes up.
- No new dependency, no network, no change to `replay`.

## Implementation plan

Each step is one small pull request with its tests, docs and changelog entry where user-visible.

1. **Planner.** `src/mutation.rs`: SplitMix64, the default lexicon and the profile lexicon, the operators, the plan
   as a pure function, minimal-range incremental changes checked with `text::apply_change`. Unit tests only; nothing
   runs it yet.
2. **Profile and flags.** `[mutation]` parsing and validation, `--mutate`, `--mutation-seed`, `--mutation-cases`; M1 to
   M3 in the catalogue, reporting `SKIP` without `--mutate`. Stock `.verdicts` files gain their `skip` lines.
3. **Scenario, M1 and M2.** Open, mutate, request, restore (without probes), `leave()`; the transcript meta line; the
   JSON `"mutation"` field. Stand-in bracket tracking and the M1 and M2 faults.
4. **Answer cap and extended checks.** Implemented: the [automatic-answer cap](#bounds) and
   [extended checks](#verdict-rules), with their [stand-in faults](#stand-in-faults-and-tests).
5. **Recovery, M3.** Implemented: settle, stable baselines, projections, polling, `expect` and `no_errors`
   ([step 5](#step-5)); the recovery faults, lawful ones included.
6. **Isolation.** Implemented: rerunning failing cases alone and writing their transcripts ([step 6](#step-6)).
7. **Stock matrix.** Implemented: `[mutation]` in the example profiles, a mutation job per server and
   `.mutation.verdicts` (a workflow change, so the maintainer merges it).
8. **Minimisation.** Experimental [M1 and K1 reductions](#step-8), following a [stand-in experiment](#step-8-experiment).

### Step 3

Step 3 runs the scenario without the parts later steps add, and says so where it matters:

- Step 3 sent no settle or baseline, and M3 was `SKIP`; [step 5](#step-5) adds them and judges M3.
- Before sending `initialize`, lspcheck checks its exact serialized request (including the profile's
  `initializationOptions`), `initialized`, optional `workspace/didChangeConfiguration`, and 1 KiB for shutdown against
  the 64 MiB cap. If they do not fit, M1 and M2 are `ERROR` and the scenario writes nothing.
- Before opening any seed file, lspcheck checks that all serialized `didOpen` notifications, bytes already written,
  and 1 KiB for shutdown fit the 64 MiB cap; otherwise M1 and M2 are `ERROR` and no seed is opened.
- The case budget and `run_timeout` are as above; planning, serialization and hashing consume the admitted case's
  budget. Before a case starts, lspcheck checks that the bytes it has written
  so far plus the case's reserve fit the written-bytes cap; the reserve counts the case's `didChange` notifications at
  their exact size, 2 KiB plus twice the URI's length for each request (step 5 adds 41 such requests per stable
  request probe: the most polls and the terminal probe), and 1 KiB for `shutdown` and `exit`. For each
  document, the restoration reserve is the largest restoration notification over every step's resulting text and
  version, plus a small margin, even if the plan ends with the clean text. Answers to the server's own requests also
  count towards the next case's check; see [Bounds](#bounds) for their admission rule (added in step 4).
- Each request's deadline is `--timeout` from when lspcheck began writing it; the step's requests are written back to
  back and then waited for in order, each until its own deadline. Answering queued server requests happens before
  that window starts. Before later writes, after each wait and before classifying a failed write, lspcheck absorbs
  queued output and checks the process and its output. A complete observation that finds the server running with
  output open at or after a request's deadline establishes its timeout when no in-time reply was received. That
  timeout remains M2's if a later request in the batch sees an exit, closed output or incomplete inspection. At batch
  settlement, replies are judged by receive timestamp: an in-time reply answers the request; a late reply is
  unanswered. Without an established timeout or any reply, a request when exit or closed output is observed belongs
  to M1; observing an exit after a deadline alone does not prove the server survived that deadline. A timeout settled
  in an earlier step also keeps its outcome if the server exits or answers later.
- Absorption is bounded by the write timeout. If it cannot drain the queued output, every request without an
  in-time answer or previously established timeout is `ERROR`. Each absence window ends at that request's deadline;
  an inspection stop after that deadline cannot excuse its timeout. The end-of-session recheck still includes frames
  spanning the deadline. An unfinished client write, including an automatic answer, makes overlapping request
  windows inconclusive from when that write began, rather than when its failure became known.
- M1's window starts once the first mutation's `didChange` is fully written and ends before shutdown. An exit or
  closed output before that boundary, or a failed first mutation write, is `ERROR`. A failed later write with observed
  closed output counts as server loss even if the process remains alive. A stop in lspcheck's inspection remains
  `ERROR`, including when a write fails and the server exits.
  At the shutdown boundary, new exit or EOF evidence supersedes a recorded delivery failure, preserving its location;
  an inspection stop supersedes either classification. Before that boundary lspcheck takes in everything it has
  already read, within the write timeout, since an end of output may be queued behind it. If it can't (answers to the
  server's requests that the server doesn't read can block it), M1 is `ERROR` unless a loss was already seen.
- A request K1 wouldn't send about the document (a `documentSelector` that doesn't select it) is skipped, and the
  round robin moves on.
- Case plans use the [transcript format above](#reports-transcripts-and-reproduction).

### Step 5

Step 5 builds [Recovery](#recovery) and M3 as above. Where the rules leave a choice, it makes these:

- Settle and baseline each have their own `settle_timeout`, and `run_timeout` counts from the end of the baseline.
  Baseline registration, writes and waits share its absolute deadline; replies after it cannot establish stability.
  The baseline's requests come before the first mutation, so M2 doesn't judge them; D1 and K1 do.
- The request probes are sent with K1's params for each document. An error, a malformed response or a report that
  isn't a full one breaks a probe's run of equal answers: it is asked again, and used only if two answers in a row
  are then equal (a server may answer with an error while it loads). Diagnostic arrays and their projected fields
  must be well formed; malformed evidence during recovery makes that probe `ERROR`, even with `no_errors`.
  Malformed pushed diagnostics before the first mutation leave that probe without a stable baseline.
- `no_errors = true` without `expect` makes "recovered" mean "no Error diagnostic" for the diagnostics probes, so a
  lingering Warning passes; with `expect = "baseline"` both must hold. `documentSymbol` and `foldingRange` are
  compared with their baseline either way. Without `expect`, the publishes labelled with version 1 read after
  `didOpen` need only agree that there is no Error (an Error has `severity` 1; a diagnostic without a severity
  isn't one), since `no_errors` is all M3 holds the text to: those read before the first mutation that differ
  without one still give the pushed baseline, the last of them, and one read later that differs from it without one
  leaves the probe judged as usual. An Error in any of them contradicts `no_errors` before any mutation, and output
  lspcheck missed from `didOpen` on may have held one, so either still makes the probe's outcomes `ERROR`. With
  `expect`, they must all equal the baseline.
- A pushed-diagnostics probe recovers on the first publish labelled with the restored version whose projection equals
  the baseline. For an unmutated document, the latest one read before the restoration counts only if it is still the
  last read by the end of `recovery_timeout`: a change to another seed document may change its diagnostics at the
  same version, so a profile with several seed documents may take the whole bound. With `no_errors`, its publishes are
  read to the end of `recovery_timeout`, and the last decides, so each case takes the whole bound. A recovery decided
  by a publish read before the restoration is `ERROR` if lspcheck may have missed output from that read on.
- A seed document whose text has never changed is still at version 1, and its publishes read after lspcheck began
  changing another seed document aren't held to its baseline. When the last of them differs from the baseline, M3 is
  `ERROR`, not `FAIL`: version 1's analysis finishing late is lawful, and lspcheck can't tell it from diagnostics that
  depend on the other document and never recovered. So in a profile with several seed files, a cross-file Error that
  never goes away fails M3 only in a document that was changed and restored, at its restored version.
- Generated edits that leave all documents at their clean text establish the restoration boundary too; recovery
  is timed from that delivery even when no extra restoration write is needed.
- Terminal probes are sent with or without an expectation; an answer equal to the baseline counts as recovered. An
  error answer to a terminal probe, or one in a frame lspcheck couldn't read, is `ERROR`, never `FAIL`.
- Polls are sent when due, never two at once: poll *n* + 1 waits for poll *n*'s replies, then for the gap. A poll still
  waiting when `recovery_timeout` ends keeps its own `--timeout` deadline; the case budget counts that last poll's
  writes and replies, so it can't overrun the case or `run_timeout`.

### Step 6

Step 6 builds [isolation](#reports-transcripts-and-reproduction). Where the rules leave a choice, it makes these:

- **Which cases.** A case is failing or erroring when its own evidence fails a check, or leaves it unknown. These
  name a case:
  - M1: the case during which lspcheck lost the server (an exit, closed output, stopped inspection, an undeliverable
    write, or an exit after an answer was withheld), with M1's verdict, `FAIL` or `ERROR`.
  - M2: a step request or recovery poll of the case left unanswered (`FAIL`), or that lspcheck couldn't deliver or
    fully inspect (`ERROR`). A request pending when the server went is M1's.
  - M3: a probe of the case seen not to recover under a stated expectation (`FAIL`, or `ERROR` when evidence was
    missed in its window), or not seen to recover (`ERROR`). An outcome made `ERROR` by its baseline (a pushed
    baseline contradicted or possibly missed) names no case, nor do the run's own errors: `no_errors` contradicted,
    a stop before every case's recovery was judged, the written-bytes cap.
  - D1, D2, D6 and K1, always `FAIL`: a position inside a character in a reply to the case's requests or in a publish
    read during the case; a publish read during the case that D2 fails on its own; a finding in a `selectionRange`
    reply to the case's requests; MethodNotFound to one of the case's requests.

  Each trouble is settled when the session ends by the rules that settle the reported verdicts: M2's failure in a
  case carries each of the case's unanswered requests' waits, and becomes `ERROR` if lspcheck may have missed a
  reply in every one; M3's failure becomes `ERROR` if a baseline or recovery window turns out incomplete, or its
  pushed baseline unstable; M1's is M1's verdict. D1, D2, D6 and K1 fail only on what lspcheck saw, which stands.
  So a case never shows `M2 FAIL` when M2 reports `ERROR` for that reason. Only checks the run reports count
  (`--only` and the profile's skips apply). A case with several troubles counts once. Three are isolated: those
  with a `FAIL` first, by case number, then those with only an `ERROR`.
- **What carries over.** The plan is a pure function of the seed, the case and the clean texts, so the isolated run
  plans the case byte for byte. Two things carry over between cases in the main run: the cursor of the requests'
  round robin, and the documents' versions. The isolated run starts the cursor where the case started it, and sends
  the versions the case sent: after `didOpen` at version 1, a document the case changes goes straight to the
  version after the one it had when the case began (LSP versions need only increase). The case's `didChange`
  notifications are then the main run's, except for the workspace's URI; a document the case doesn't change stays
  at version 1. The server's own state can't carry over: what it cached or remembers of earlier cases, and its
  timing.
- **Reproduced.** An isolated run is the scenario's own code (open, settle, baseline, the case's steps, restoration,
  recovery and `shutdown`) with one case, and its troubles are gathered the same way. Like `replay`, it judges
  nothing: its verdicts and observations reach no report, no cross-cutting check and no exit status. A trouble is
  seen again when the isolated run has one of the same check and verdict in the case, on any request; one not seen
  again was judged and missed unless the isolated run couldn't judge its check. M3 is judged per probe: the
  isolated run judged it if one of the probes the main run's M3 troubles of that verdict in the case named passed or
  failed there, after the end-of-session rechecks; with no stable baseline for it, or an inconclusive outcome, it
  wasn't. Any other check is judged unless the isolated run stopped (lost the server, or the written-bytes cap).
  `reproduced` combines them like a logical and: `true` when every trouble was seen again, `false` when one that was
  judged wasn't, and otherwise `null`. The detail names each trouble with what it was seen in (a request's method, a
  probe, or the step during which the server was lost), and the isolated run's when it saw it only elsewhere (an M2
  failure names each method the case left unanswered, in the order sent and without repeats, up to three and then
  how many more, leaving out a method whose every wait had output lspcheck didn't inspect, since its reply may have
  been there; an M2 error names them all): `reproduced: M2 FAIL in textDocument/hover, alone in
  textDocument/foldingRange`, `not reproduced: M2 FAIL in textDocument/hover and workspace/symbol not seen again`,
  `unknown: M3 FAIL in publishDiagnostics of main.lua not judged alone: no stable baseline for publishDiagnostics of
  main.lua`, then what only the isolated run saw.
- **When it can't run.** An isolated run starts only while the run's deadline (`run_timeout` from the end of the main
  run's baseline) leaves the startup timeout, twice `settle_timeout` and one case budget, and it keeps that deadline,
  so its case is admitted by the same rule as any other. Each isolated session has its own 64 MiB written-bytes cap.
  When there isn't room, when the session can't start, or when it stops before the case starts (`initialize`
  failed, the server exited during the baseline, the case wasn't admitted), `reproduced` is `null` and the detail
  says `not run:` and why, never "not reproduced".
- **Report.** `"mutation"` gains `"isolated"`, always present, empty when no case had a trouble: one
  `{"case", "transcript", "reproduced", "detail"}` per case, where `transcript` is the file's name in `--transcripts`
  or `null`, and `reproduced` is `true`, `false` or `null`. The terminal report adds a line per case after the
  checks (`mutation case 3 alone: reproduced: M2 FAIL in textDocument/selectionRange`, then the transcript's path),
  and the Markdown report a list.
  JUnit is unchanged, and so is the schema id.
- **Transcripts.** With `--transcripts DIR`, each isolated run writes `mutation-case-<k>.jsonl`, an ordinary session
  transcript that `replay` replays, with a note naming the case. Without it, isolation still runs. One that can't be
  written leaves `transcript` `null` and says why in `detail`; the report and exit status are the main run's as ever.
- Isolation is part of `--mutate`, with no flag of its own. It adds at most three sessions, each usually seconds
  long, and only to a run that found a trouble.

### Step 8

`--minimize` requires `--mutate`. Ordinary [isolation](#step-6) runs first. The search takes the
first reproduced case with a matching failure in a selected check. It follows one observation
from the main run through isolation and every successful trial.

- **M1** requires the same exit status or signal, first observed during the request batch after
  the same original step's `didChange` was written. The search keeps at least one request attempt
  on that step so it can observe the exit before restoration. A closed output pipe alone, an exit
  seen during a change or restoration, and a later exit during cleanup don't qualify. The timing
  tells us when lspcheck noticed the exit. It cannot prove which edit caused it.
- **K1** requires a timely `MethodNotFound` answer to the same method at the same original step
  and request slot. The normal K1 rules still apply, including withdrawals. A late duplicate,
  a baseline or recovery probe, or an interrupted case cannot supply this evidence.

The search tries omitting other steps, keeping just the target request or observation attempt,
then removing individual steps and edits. It always starts from the original plan. A retained
edit must still remove the same bytes. A retained position must map unambiguously into the
changed text, including around Unicode characters and CRLF. Whole-document requests use the
new document, and workspace queries retain their text. A trial requires the same seed texts,
position encoding, sync kind and selected method list. A timeout on a step request or incomplete
output inspection can prevent confirmation.

Every attempt uses a fresh session with the [isolation admission rule](#step-6) and the original
`run_timeout` deadline. At most **16 sessions** follow the main mutation run, including ordinary
isolation and **three fresh confirmations** of the chosen smaller plan. Cleanup still runs when
time runs out. A candidate must be smaller than the isolated case in each successful run, comparing
steps first, then edits, then fully written step requests. Baseline and recovery probes don't count.
The search can miss a smaller case and makes no guarantee of minimality.

When the run reaches isolation, `mutation.minimization` in JSON gives the `case`, `check`, number of
`sessions`, `original` and `reduced` counts, `detail` and `transcript`. The terminal and Markdown reports
show the detail and any saved path. Without a confirmed reduction, `reduced` and `transcript` are
`null`. Without `--transcripts`, the search still runs and `transcript` is `null`.

With `--transcripts DIR`, the last confirmation is saved as `mutation-case-<k>-minimized.jsonl`
only if that path is free. A write failure is noted in the detail. The recording includes the
projected edits and the one-based `original_steps` in the mutation meta line. Replay the file
to repeat the shorter conversation. Rerunning the seed gives the original plan. No search result
affects verdicts, exit status, JUnit, comparisons or portable baselines.

### Step 8 experiment

A separate prototype tried to shorten 39 isolated cases from the stand-in, using seeds 1 to 12
with each of two faults. It matched 11 exits after a change (`exit-on-unbalanced`, status 5)
and 28 `MethodNotFound` replies (`method-not-found-while-unbalanced`). It required the same
original step and, for K1, the same request. A timeout was inconclusive.

Each reduction took 5 to 9 sessions, including the original attempt and three confirmations.
All 39 cases reproduced in one step and 32 needed only one edit. A second reduction gave the
same results. The clean stand-in completed every reduced case.

The experiment used one synthetic file, incremental changes, UTF-16 positions and one request
at a time. It relied on the stand-in publishing diagnostics for every version to tell which change
preceded an exit. Other servers can skip versions. The [CLI implementation](#step-8) uses
request batches to observe exits and shares the deadline with isolation.

## Decisions

The proposal left these questions open; the maintainer settled them on 2026-11-11.

- **A recovery not seen, without a stated expectation, is `ERROR`, not `N/E`.** lspcheck's verdicts define `ERROR` as
  "the result is unknown: … a timeout ran out", which is exactly this case, and `N/E` as a run that produced no
  evidence, which this one did. `N/E` would also hide a server that never recovers. A server whose answers lawfully
  drift exits 2 under `--mutate` until its profile states an expectation, narrows `recovery.probes`, or skips M3 with
  a reason; the detail says which.
- **M1 to M3 are listed as `SKIP` without `--mutate`.** Every report and verdicts file keeps the whole catalogue, as it
  does for checks that don't apply to a server, and shows what wasn't run. `SKIP` doesn't affect the exit status.
- **D1, D2, D6 and K1 are extended, as proposed, not duplicated as new checks.** A check names a rule, and the rule
  doesn't change with the text; the cross-cutting checks already gather evidence from every scenario. The detail names
  the scenario and case, so a failure found only under `--mutate` is clear, and default runs (and the stock baselines)
  don't change.
- **`--strict` covers the M checks** like every other `POLICY` check: no exception to explain.
- **The default case count stays 20.** Step 7 [measured it on the stock servers](mutation-stock-servers.md#case-counts)
  and found no reason to change it; the matrix is to run 10 cases, as measured.
- **No lexicon presets yet.** Profiles spell out their lexicon. If the stock profiles in step 7 repeat the same tables,
  presets can be added then, as data.
- **Servers that take no changes stay skipped.** Mutating them by `didClose` and `didOpen` would test a different thing
  (reopening, not editing), and none of the servers tried so far needs it.
- **`semanticTokens/full` isn't a recovery probe** in the first version. Comparing it through its legend can come later
  if the other probes prove too few.
