# lspcheck design

Drafted 2026-11-04. Licence: Apache-2.0. Language: Rust.

**Status:** milestones M0 and M1 are done: the transport, process, and session layers, the stand-in server, and checks F1 to F8, J4, and L1 to L9. M2 is done: J1 to J3, J5 to J7, C1 to C3, D1 to D6 and [`replay`](#report). F1, F2, F8, J1, J2, J5, J7 and L9 are judged across every scenario, and J3 follows its [scenario coverage rules](#json-rpc-correlation). M3 is under way: v0.1.0 is released with prebuilt binaries for five platforms (each checked against the stand-in on its own platform, with SHA-256 checksums and build provenance), after a manual run against gopls, rust-analyzer, lua-language-server and basedpyright. v0.2.0 adds [profiles](#profiles-optional-toml) (`[server]`, `[workspace]`, `[client].initialization_options` and `configuration`, `[document]`, `[allow]`) with example profiles for those four servers, [K1 and R1 to R4](#capabilities-and-robustness), and [JUnit and Markdown reports](#report); the [stock-server CI matrix](../ci/stock-servers/README.md) is implemented; `[client.capabilities]` came later (see below). v0.3.0 adds [K2](#capabilities-and-robustness). v0.4.0 expands the [example profile catalogue](../examples/profiles/README.md) to 18 servers and the [stock-server CI matrix](../ci/stock-servers/README.md) to 11, accepts unknown values of the tag and kind enumerations clients must tolerate in K2, refines [K2's failure detail](#capabilities-and-robustness), and [isolates Content-Type probes](#framing-and-output). M4 is done (see the [integration milestone](#milestones)). v0.5.0 adds experimental [seeded source mutation](source-mutations.md), steps 1 to 7 of its plan: under `--mutate`, M1 to M3 are judged, D1, D2, D6 and K1 also judge the mutated texts, and the first three failing or erroring cases are run again alone; the stock example profiles have `[mutation]` sections, [measured on the pinned servers](mutation-stock-servers.md), and the stock matrix runs a mutation job per server against its recorded `.mutation.verdicts`. See the
[mutation reference](source-mutations.md) for the implementation and
[stand-in experiment](source-mutations.md#step-8-experiment).
D6's [candidate rules](#documents-and-positions) apply in the documents and mutation scenarios.
v0.6.0 warns on stderr about a short mutation case start window, summarizes the server's Error and Warning messages
during mutation in the [reports](#report), makes F1 `ERROR`, not `FAIL`, on a frame lspcheck's own cleanup may have
cut short, and keeps K1 from passing on output it didn't see.
v0.7.0: a profile's [`[client.capabilities]`](#profiles-optional-toml) is merged over every initialize's client
capabilities, and L2 judges the encoding offer actually sent, in every scenario's first initialize. K1 no longer
judges a MethodNotFound for a request the server may have withdrawn: one whose method it had registered or
unregistered dynamically, or one it could register dynamically when lspcheck missed output before the answer.
v0.7.1: L5 is judged in a scenario of its own, `after-shutdown`; L4's and L5's scenarios go on answering the server for
300 ms before `shutdown`; the workspace path is canonical on Windows too; and the sentinel stops the server's process
group when lspcheck is stopped partway.
v0.8.0 adds [L9](#lifecycle) on Windows and stops the server's job if lspcheck is interrupted. On Linux and
macOS the sentinel also cleans up the temporary workspace. Profiles can
[remove client capabilities](#profiles-optional-toml) before merging their overrides.
[F1 and F2](#framing-and-output) check JSON bodies beyond the decoder's nesting limit. F1 reports `ERROR`
when closing stdin to stop the server may have cut a frame short.
The [stock-server matrix](../ci/stock-servers/README.md) now tests the virgil-lsp release archive in both modes.
The [contributor guide](../CONTRIBUTING.md) shows how to exercise a check with the stand-in and report the evidence.
Pull requests have an [integration check](#how-we-know-it-works) for the stock servers and release builds.
v0.9.0 can [compare two saved reports](regression-comparison.md) for regressions and lost coverage
and save the comparison as JSON or Markdown. Comparisons warn when recorded run settings differ.
v0.10.0 adds [portable baselines](portable-baselines.md) and records
[failure causes](regression-comparison.md#failure-causes) for J2, J5 and K2 so a comparison can flag
a new violation of a check that already failed. The [GitHub Actions example](../examples/ci/README.md)
reads a portable baseline from the pull request's base commit.
v0.11.0 records K1 failures by method and compares
[which methods K1 judged](regression-comparison.md#k1-method-coverage) across runs.
v0.12.0 records [failure causes](regression-comparison.md#failure-causes) for J4, L5 and R1 in full
reports and portable baselines. The CI example pins this release and shows how to
[upgrade an existing baseline](../examples/ci/README.md#upgrade-to-v0120).
The development build can [confirm repeat runs](portable-baselines.md#confirm-repeat-runs) before baseline export.
It adds causes for D1, D3, D4, D5, D6, F1, L1, L3, L4, L6, L7, R2 and R4 in both formats.
Comparisons show the recorded causes when a check first fails and additional causes when it fails again.
CI can [require the same K1 methods](regression-comparison.md#k1-method-coverage) in the next run.
The development build also adds experimental [mutation minimisation](source-mutations.md#step-8)
for a reproduced M1 exit or K1 `MethodNotFound` reply.
The CLI shows first-run examples, groups options by task and offers a [brief terminal report](#report)
with startup diagnostics. The development build includes the [example profiles](profiles.md#use-an-example),
offline guidance for every check and optional scenario progress.
For usage, see [running checks](running-checks.md) and [server profiles](profiles.md).
The [changelog](../CHANGELOG.md) lists changes by release.

## Purpose
A command-line tool that starts **any** language server binary over stdio and checks that it speaks the protocol
correctly: framing, JSON-RPC correlation, lifecycle, cancellation, document positions, and process cleanup. It needs no
knowledge of the server's language for its core checks. It reports what it checked, what it could not exercise, and a
transcript that reproduces each failure.

```
lspcheck -- gopls                          # default checks, temp workspace, no profile
lspcheck --profile go.toml -- gopls serve  # with a sample workspace and settings
lspcheck --json report.json --junit junit.xml --transcripts out/ -- ./my-server --stdio
lspcheck list                              # the check catalogue with spec references
lspcheck replay out/after-shutdown.jsonl -- ./my-server   # re-run one failing session
```
See the [README](../README.md#exit-status) for exit statuses and `--strict`.

## Non-goals
- Not a certification or "LSP compliant" badge. Each check states its basis, and the report lists what wasn't exercised.
- Not semantic correctness of answers (hover text, definitions): that needs language oracles. The opt-in
  [mutation scenario](source-mutations.md#recovery) checks recovery without a language-specific correctness oracle.
- Not coverage-guided fuzzing (LSPFuzz does that with instrumented builds).
- Not an editor or client test.

## Verdicts
Each check has a **basis**: `MUST` (a normative spec rule), `SHOULD` (a spec recommendation), or `POLICY` (hygiene the spec
doesn't mandate, such as exiting on end of input). Each result is one of:
`pass`, `fail`, `skip` (see [SKIP semantics](../README.md#verdicts)), `not-exercised` (applicable but the run produced
no evidence, e.g. no non-ASCII output was ever seen), or `error` (the checker or environment failed; never a pass).
Lessons from virgil-lsp: an unexercised check must never render as a pass, and a checker failure must keep the first
useful evidence rather than be replaced by a cleanup error.

## Check catalogue
Each session starts a fresh server process unless noted, so one failure can't contaminate the next. Spec references
are to LSP 3.17 and JSON-RPC 2.0.

### Framing and output
| ID | Basis | Check |
|---|---|---|
| F1 | MUST | Every byte the server writes to stdout, from spawn to exit, belongs to a well-formed frame (startup banners, logs and stray newlines fail). A frame (its header section or body) that lspcheck sees the stream end inside only after it has begun stopping the server's processes makes F1 `error`, not `fail`: lspcheck may have cut it short, and a too-large `Content-Length` looks the same. When a server is still running at the end of a scenario, stopping it begins with closing its stdin, which can make it exit before any signal; the close that tests L8 isn't part of stopping it, so a frame the server leaves unfinished then still fails. What counts is when lspcheck *saw* the end: a server that closed stdout mid-frame and kept running fails if lspcheck saw the end before it began stopping it, and is given `error` if lspcheck saw it only after, including when a leftover process was found; when the server exits by itself and the leftover scan finds nothing, lspcheck waits up to 5 s for the end of the stream before signalling the process group, so an end the server caused before exiting still fails. A header section that the end of the stream cuts off fails only if it couldn't have become valid (say, a `Content-Length` that isn't a number). |
| F2 | MUST | Each frame's `Content-Length` counts the body's **bytes**, not its characters or UTF-16 code units. A frame whose body isn't JSON fails F2 when a complete JSON value with non-ASCII text (and any whitespace after it) starts the body, no header section starts at the declared end, a valid header section or the end of the output follows the value, and the declared length is exactly the value's length in characters or UTF-16 code units. Any other wrong length breaks the framing and is left to F1, so that a server whose bodies or headers are malformed in some other way can't be blamed for this mistake by coincidence. Parsing is bounded by 4 × `Content-Length` bytes (enough for any value of that many characters); the search for header sections is bounded, and frames left unchecked make F2 `error` rather than `pass`. To get non-ASCII output, the framing scenario sends a request whose string id has some (once F5 has shown the server reads such input). `not-exercised` if no readable frame carried non-ASCII text. |
| F3 | MUST | Input split across writes is read: a request whose header is written one byte per write and whose body is cut at seeded points, then (when F5 passed) one cut inside 2-, 3- and 4-byte characters. The writes are 10 ms apart, so a server reading promptly sees them separately. |
| F4 | MUST | Several frames in one write are all read (two requests with a `$/setTrace` notification between them). |
| F5 | MUST | A `didOpen` whose text has 2-, 3- and 4-byte UTF-8 characters keeps the stream in sync: a following request, with such characters too, is answered. The `didOpen` is sent only when the server asks for open and close notifications (`textDocumentSync` a kind other than None, or `openClose: true`). |
| F6 | MUST | A `Content-Type: application/vscode-jsonrpc; charset=utf-8` header is accepted (it's an optional header the client may send). |
| F7 | SHOULD | The legacy `charset=utf8` spelling is treated as UTF-8. |
| F8 | SHOULD | A `Content-Type` the server sends declares UTF-8 (or the legacy `utf8`), the only supported charset. |

When decoding a body fails, lspcheck checks that the declared bytes are UTF-8 and contain exactly one JSON value.
This second pass checks syntax iteratively, so it can reach the end even when the decoder stopped at the 128th
nested array or object. Invalid UTF-8 or JSON fails F1 and remains evidence for F2's length check. If the syntax
is valid, the frame counts for F1 and its non-ASCII bytes count for F2. Only the message contents are missing.
Checks that depend on them use the same arrival window as for a skipped frame. Inspection resumes at the next frame.

F3 to F5 share the `framing` scenario, in the order F4, F3's first part, F5, F3's second part; F6 and F7 have a
`content-type` scenario of their own, F6 first. Each starts a server: a server that refuses the optional `Content-Type`
header often exits (terraform-ls 0.39.1 exits on F7's `charset=utf8`), and one that reads split or multibyte input
wrongly is left out of step, so in one scenario either kind would leave the other's variants undecided. In each
scenario, after `initialize`, a plain request for an unknown method (which must be answered, see J4) shows that the
server answers such probes. Each variant then sends probes written its own way, and fails if one goes unanswered.
After a variant that didn't pass, a plain probe checks the server is still in step; if it isn't, the scenario's
remaining variants are `error`, since their failure would say nothing new. If the first plain probe goes unanswered,
the scenario's variants are all `not-exercised` (or `error`, when lspcheck's own evidence was incomplete). `initialize` itself
is sent whole, because a missing reply to it can't be told apart from a slow start.

### JSON-RPC correlation
| ID | Basis | Check |
|---|---|---|
| J1 | MUST | A reply's `id` is the same value as the request's: a number stays a number with the same exact value (`7` and `7.0` are the same; no rounding through floating point), and `"7"` stays a string. A reply that is only loosely equal (the number spelled as a string, or equal only after rounding) fails with both spellings; a request with a string id and one with a number id must each be answered exactly somewhere in the run. |
| J2 | MUST | No response is unmatched: no duplicate for a request already answered, none to an id lspcheck never sent, and none read before its request was sent. Responses with a null id and those to a request lspcheck couldn't deliver are lawful; loosely equal ids belong to J1. A request that never got its reply is judged by the check that sent it. |
| J3 | MUST | No response to notifications, including unknown ones and unknown `$/` ones. A response without an id (`id` missing or `null`) read after `initialized` (a reply to `exit` included), in a scenario whose input is all well formed (every one but `framing`, `content-type`, `pre-initialize` and `not-json`), answers one of lspcheck's notifications. |
| J4 | MUST | An unknown request method gets a well-formed error `-32601` MethodNotFound (by J5's rules: integer code and string message); an unknown `$/` request too. Each delivered request's wait is tracked separately, so an unanswered delivered request fails J4 even if the next request can't be sent or output was missed only during the other request's wait. |
| J5 | MUST | Envelopes: `"jsonrpc": "2.0"`, exactly one of `result`/`error`, error `code` an integer and `message` a string; request ids integers or strings, response ids integers, strings or `null`, integers (ids and error codes) within LSP's signed 32-bit range; `params`, when present, an object or an array. |
| J6 | MUST | Concurrent requests (sent before any reply) are each answered with the right id; order may differ. |
| J7 | MUST | Server-to-client requests don't reuse an unanswered id, and the server keeps serving after lspcheck answers them (judging rules below). The id's type and range are J5's. |

J1, J2, J5 and J7 are judged across every scenario from the responses and messages seen. The `json-rpc` scenario exercises J6
and J3: after `initialize`, four requests are written before any reply is read (two numeric ids, one numeric string and
one non-numeric string), and each must be answered with its exact id in any order; then two unknown notifications are
followed by two probes; this guarantees J3 is exercised. Across the other scenarios with well-formed input, any response
without an id read after `initialized` fails J3 too, since it can only answer a notification (C3 leaves to J3 the ones
it can't attribute to a cancel). The `not-json` scenario is excluded because its complete body is deliberately not JSON
and a null-id ParseError is lawful there. A write of lspcheck's that stops partway through a frame may also get a
null-id ParseError; a frame lspcheck skipped or couldn't read since `initialized`, or such a write, makes a pass an
error. If lspcheck couldn't read a frame or decode its message in any scenario, J1, J2, J5 and J7 each report
an error unless a violation was seen. The missing message might have held what they judge.

A message with a request's id but no well-formed outcome ends lspcheck's wait for that request, so one such reply
doesn't stall the waits after it. J5 fails it. A well-formed outcome is what J5 accepts: exactly one of `result` (any
value, `null` included) and `error`, and the error an object with an integer `code` in the signed 32-bit range and a string `message`. C1, R4, and
C2's plain requests, which ask for an answer, keep waiting past such a message for an answer with the same id until
the request's deadline, the same deadline as the first wait. Only a response read once lspcheck registered the request
counts, as for the session's own matching. If none comes, they treat the request as unanswered and say in their detail
that such a message came.

J7 treats an earlier request as unanswered when lspcheck never wrote its whole answer. For a completed answer,
J7 times a reuse against when lspcheck began writing it: only a request read before then was certainly sent before
the server could have had the answer. Reusing an id at or after that time is treated as lawful if the earlier answer
was written in full. lspcheck answers `workspace/configuration` using the [profile rules](#profiles-optional-toml),
and returns the workspace for `workspace/workspaceFolders`, `applied: false` and
`success: false` for `workspace/applyEdit` and `window/showDocument`, `null` for registrations, progress tokens,
`window/showMessageRequest` and the refresh requests, and MethodNotFound otherwise. These automatic answers are subject
to the [mutation scenario's answer bound](source-mutations.md#bounds). A server that stops answering after an answer
may have stopped for another reason,
so that alone is never J7's failure. When the evidence is complete and no unanswered id was reused, J7 passes when
the server answers at least one request lspcheck sent after completing an answer to a server request. It is an error
when no answer was followed by service but at least one was followed by unanswered requests, and not exercised when
the server sent no requests or lspcheck sent none after completing an answer.

### Lifecycle
| ID | Basis | Check |
|---|---|---|
| L1 | SHOULD | A request before `initialize` gets a well-formed error `-32002` (by J5's rules); a notification sent before it (`workspace/didChangeConfiguration`) is dropped without a reply: no response other than those two answers may arrive before the answer to `initialize`. If lspcheck may have missed output in that time (a frame it skipped or couldn't read), L1 is `error` instead of passing. The time ends where the answer to `initialize` was in the stream (when it was read, not when lspcheck took it in), before `initialized` and the profile's settings are sent. A frame lspcheck skipped that arrived in the same read as that answer has the same time and still makes L1 `error`. |
| L2 | MUST | `initialize` returns an object with `capabilities`; a chosen `positionEncoding` is one the client offered (lspcheck's default offer is `utf-8` first, `utf-16` last; a profile can [change it](#profiles-optional-toml), and the detail then names it). UTF-16 passes even when left out of the offer, with a note, since clients always support it. The encoding rule is judged on the first successful initialize of every scenario, each against the offer sent with it, since a server may choose differently for each; a failure names the scenarios and the offer. A first initialize answered only after its wait ended is judged too, from the result lspcheck read later, even during cleanup. A violation seen there fails L2 even when the lifecycle scenario's L2 ended in `ERROR`, for example because its own initialize got no reply within `--startup-timeout`. Without a violation seen, L2 is `ERROR`, naming the scenario, when a scenario's first initialize got no result lspcheck saw and lspcheck missed output while it waited (a skipped or unreadable frame, or inspection that stopped), since the result may have been there. L2 is reported by the lifecycle scenario, and wanting it runs every scenario; a verdict settled from another scenario's initialize comes from the first such scenario, so the report links its transcript. The result is judged even if lspcheck can't send `initialized` after it; the lifecycle checks that need the server initialized are then `error`. |
| L3 | POLICY | A second `initialize` gets a well-formed error (by J5's rules: an integer `code` in the signed 32-bit range and a string `message`) and the server keeps serving: a plain request answered before it is answered after it too. |
| L4 | MUST | `shutdown` returns `null` and the process keeps running until `exit`. An error, which LSP allows for an exception during shutdown, passes too if the process keeps running; the detail names it. The error must be well formed by J5's rules (an integer `code` in the signed 32-bit range and a string `message`), and not MethodNotFound (`-32601`), since every server must implement `shutdown`. Any other result or error fails. Before sending `shutdown`, lspcheck answers the server's requests for 300 ms so that it has finished starting up. The process must still be running when lspcheck looks just before it writes `exit`. |
| L5 | SHOULD | Requests after `shutdown` get a well-formed error `-32600` InvalidRequest (by J5's rules; tested with `workspace/symbol`, in a process of its own, so how the server took L3's second `initialize` doesn't matter; before sending `shutdown`, lspcheck answers the server's requests for 300 ms so that it has finished starting up; if it is seen gone within a 300 ms margin after replying to `shutdown`, before the request is sent, L5 is `not-exercised`, as L4 judges exiting before `exit`; a server that exits without answering the request fails L5). |
| L6 | SHOULD | `exit` after `shutdown` ends the process with status 0 within the deadline. |
| L7 | SHOULD | `exit` without `shutdown` ends it with status 1. A process that already exited before lspcheck sent `exit` leaves L7 not exercised, as L6. |
| L8 | POLICY | End of stdin without `exit`, after `initialize`, ends the process within the exit deadline, with any status (prevents orphaned servers). |
| L9 | POLICY | After exit no descendant remains. Profiles can allow named long-lived daemons. Where lspcheck can't see an escape through `setsid`/double fork whose parent has exited (macOS), a pass says so in its detail; where it can't confirm one found through its living parent (macOS), the check is `error`. |

If lspcheck cannot determine whether the server is running after a valid `shutdown` reply, L4
and L6 report `ERROR`. A wrong reply still fails L4. A confirmed premature exit leaves L6
unexercised because lspcheck had no chance to send `exit`.

While it waits for the process to exit after `exit`, lspcheck keeps reading and answers the server's requests: a
server may read `exit` but handle it only once a request it sent just before is answered (gopls does this with the
progress token it asks for after `initialized`), and lspcheck sends `exit` without pausing. lspcheck watches for the
exit while it waits and while it writes an answer, which can take until the deadline (a process the server left behind
may hold its stdin without reading it), but not while it prepares one, which can take seconds for a large
`configuration`. A check is judged by what lspcheck saw:

- An exit it saw by the deadline is judged by the exit status.
- A server still running fails L6 or L7 only if lspcheck saw it running a whole exit timeout after Q, the last time
  lspcheck went back to waiting with nothing of the server's left to handle (after it wrote `exit`, after each message
  it took in, and so after each answer it wrote in full), with Q no later than the deadline. lspcheck looks once the
  server has been quiet that long, counting its reads of the server's stdout and stderr too; just before it looks, it
  idles 20 ms so its readers can catch up (a bare yield could let it look before readers the I/O driver had just
  woken, as after lspcheck itself stalled while the server was blocked writing to a full stderr pipe; a 20 ms idle
  that overran three times over is repeated), takes in what they queued, and if there was anything it waits again. A server quiet
  since `exit` is looked at by the deadline. One that spoke after it, as lua-language-server does when it asks for
  `workspace/configuration`, is looked at up to twice the timeout after `exit`. Building an answer to a server request isn't interrupted, so a
  very large one (such as a big `[client].configuration`) can extend the wait by the time it takes; its write is
  bounded as usual. Once the session has ended, the
  failure stands only if lspcheck read no byte of stdout after Q, up to the end of the session (whether or not it
  inspected it, and even as it stopped the server); every request the server sent in the session had its answer
  written in full by Q; and lspcheck lost nothing that could have held a request: no frame skipped or unreadable, no
  inspection stopped before the look, and no message that isn't JSON-RPC, which lspcheck doesn't answer. The server
  then had `exit` and every answer for a whole timeout: a pipe is first in, first out, so every request it ever wrote
  was read by Q, and it wasn't blocked writing more. Otherwise the check is `error`, saying which condition didn't
  hold.
- Anything else is `error`: output lspcheck was still handling, or reading, past the deadline (the wait ends then, as
  the server can no longer show a whole quiet timeout by twice the timeout); an exit lspcheck saw only after the
  deadline, with both times, whatever its status; or a process lspcheck couldn't look at. So a server that ignores
  `exit` but writes to stdout more often than once per timeout, or writes to it as lspcheck stops it, is `error`, not
  failed. Stderr counts only during the wait, since terraform-ls writes to it as lspcheck stops it.

L9 checks what the server left running when it exited on its own. A scenario where lspcheck had to stop the
server doesn't count.

On Windows, the server and its children inherit lspcheck's job object at creation. Before spawning the server,
lspcheck checks that the job contains no other programs. It excludes Windows' own console host
(`System32\conhost.exe`). After the server exits, lspcheck opens each listed process and checks job membership
and liveness through its handle. It lists the job again while holding the handles, in case a process started a
child and exited during inspection. Cleanup verifies membership on each handle it uses to stop a process,
so a reused process id can't cause it to stop an unrelated process. If job setup or inspection fails, sessions
overlap, or processes from an earlier session remain, the search is inconclusive. The job itself stays open
until lspcheck exits.

On Unix lspcheck searches the server's process group and all descendants of its members, even those that left
the group (so a child that called `setsid` is found while its parent lives). On Linux, where lspcheck is a child
subreaper, it also finds processes reparented to lspcheck and their descendants. Group membership and reparenting
both establish that a process belonged to the server. A parent link alone needs confirmation because a process
listing takes time and a parent's pid may meanwhile pass to an unrelated process. On Linux a second listing, begun
after the first, must show the same parent (same pid and start time, in clock ticks since boot, which the wall clock
doesn't move), still a group member or reparented if it was one, still named by the same child, and the child didn't
start before the parent. While links keep changing, lspcheck lists again, a few times at most; what it confirmed
meanwhile stays confirmed, and what it couldn't stays unconfirmed. On macOS `ps` gives start times only to the second,
from a wall clock that may be stepped, which can't show that a pid stayed with one process, so a process found only
through its parent is never confirmed there. L9 fails on a confirmed process whose name isn't allowed; when only
unconfirmed processes are left, it is `error`, naming them and why their links weren't confirmed. Every search has one
deadline, 5 s after the grace: no listing starts after it, and each `ps` run gets at most 5 s and no more than the time
left. A listing already under way finishes, and a `ps` run that times out is given up to another second to be reaped,
so a search can end a little past its deadline, but always within a bound. The final cleanup sweep keeps scanning
for up to 2 s. A failed scan is retried and its error goes in the transcript if no later scan succeeds. L9's
cleanup warning names survivors of the last successful scan. Only fresh observations can authorize cleanup.
On macOS lspcheck reads at most 16 MiB of `ps`'s output; more, or a read cut short, makes the search fail.
It searches again until it finds none or the 1 s grace has passed. A process counts as left behind only if a search
begun once the grace is over still finds it, since one begun earlier may have seen a process that exited before the
grace ended. For the same reason a search that fails earlier is tried again, and only the failure of one begun once
the grace is over makes L9 `error`, unless another scenario showed a leftover. Allowed names are applied to each
process found, confirmed or not.

### Cancellation
| ID | Basis | Check |
|---|---|---|
| C1 | MUST | `$/cancelRequest` for a pending request still yields exactly one response: a result, error `-32800` RequestCancelled (advised), or another error. |
| C2 | MUST | Cancelling an unknown id or an already-answered id produces nothing and the server keeps serving. |
| C3 | MUST | No response to `$/cancelRequest` itself. |

C1 to C3 share one scenario. After `initialize` and a plain request, lspcheck sends one request (`workspace/symbol`
when the server advertises `workspaceSymbolProvider`, otherwise an unknown-method probe) and its `$/cancelRequest`
before reading anything, waits for the request's response, and sends a plain request. Next it cancels an id it never
sent and then that plain request, if the server has answered it (with a well-formed outcome, as above, by its
deadline), each cancel followed by another plain request. Finally it shuts the server down. C2's finished request has
an id of its own, and lspcheck never names the cancelled request again, so a late second response to the cancelled
request is C1's evidence and nothing else's. C2 tests both cases even when the cancelled request goes unanswered. A
reply to a cancel can come at any time, so the verdicts are given at the end, over everything read before `exit` was
sent:

- the cancelled request's response is the first with its id and a well-formed outcome; a message with the id but none
  is J5's finding, not C1's response. A second response with a well-formed outcome fails C1, whenever it is read;
- C2 fails on only two things: a response carrying the never-sent id, and a plain request after the cancels that gets
  no answer by its deadline, with that wait read in full. A response carrying the finished request's id read after its
  cancel may be a late second answer to that request (J2's finding) rather than a reply to the cancel, whatever it
  holds, so C2 is `error`. That includes RequestCancelled (-32800): a server may send one for a request it was still
  tidying up after. So C2 can't fail on the finished case, only be `error`. If the plain request got only a message with
  its id but no well-formed outcome by its deadline, it may still be pending, and cancelling it would be lawful:
  lspcheck cancels only the never-sent id, and C2 is `error` (the finished case wasn't exercised) unless that case fails
  it;
- a response without an id (`id` missing or `null`) can't be matched to the notification it answers, and until `exit`
  lspcheck sends only `initialized` (and, with a profile's settings, `workspace/didChangeConfiguration`) and the
  cancels. C3 fails only on a MethodNotFound (-32601) error read after lspcheck began writing the first cancel whose
  `message` names `$/cancelRequest` as a whole token: not as the start of a longer name such as
  `$/cancelRequestMetrics`, and not elsewhere in it, such as in the error's `data`. Any other is `error` for C3, since
  it may answer `initialized` or the settings (answering any notification is J3's failure), and that includes an
  error with another code that names `$/cancelRequest`, such as `initialized` failing to set up cancellation. One read
  before that write began can't answer a cancel and is left to J3. C3 accepts one ambiguity: a server could answer
  `initialized` or the settings with a MethodNotFound that names `$/cancelRequest`, and C3 would take it for a reply to
  the cancel. Nothing in an id-less response says which notification it answers, and a server that names the cancel
  in a MethodNotFound is almost always answering it.

An answer to C1's cancelled request, or to one of C2's plain requests, read after lspcheck stopped waiting
(`--timeout`) but before `exit` still answers it: the timeout is lspcheck's limit, not the protocol's. C1 judges such
an answer as it would a timely one; a C2 plain request answered that way makes C2 `error`, not `fail`, and no longer
keeps C3 from being judged. So a missing answer is excused by output lspcheck missed any time before `exit`, not only
while it waited. Only a response read once the session registered the request counts.
If the server stopped answering, what it didn't send can't be judged, so those checks are `error`. A pass is also
`error` when lspcheck missed something where that check's evidence would be: a frame it skipped or couldn't read, a
server request it couldn't answer (the server may be waiting for it), or reading that stopped. For C1 and C3 that is
from the cancelled request, and for C2 from its first cancel, each until `exit`. A missing response is excused only
by something missed while lspcheck was waiting for it.

lspcheck times what it missed as spans, from the arrival of the first byte it couldn't inspect to the moment it knew
it had missed them, so a frame that began before a wait and ended after it still counts for that wait. Reading stops,
too, when stdout is still open as cleanup stops waiting for its end: anything sent from then on went unread.
If the server ends stdout after the header and before sending any of the promised body, F1 fails.
That frame cannot have held a reply, so it leaves the wait window complete. J1, J2, J5, J7 and K2
still need to inspect every frame to pass. See the [gopls example](comparison-inputs.md#why-gopls-results-vary).
Some losses appear later. A frame still arriving when a verdict is reached may turn out to be cut short when the stream ends.
So every `PASS` and `NOT EXERCISED` that relied on nothing being missed in a window is checked again at the end of its
scenario, once the server's output has been read to the end, and becomes `ERROR` if something missed falls in that
window. A missing response is checked the same way and becomes `ERROR` rather than `FAIL`. A failure lspcheck saw
directly is never replaced.

### Documents and positions
D1 to D6 are done.

| ID | Basis | Check |
|---|---|---|
| D1 | MUST | Every judged position in a reply or notification about an open document is at a character boundary of the text it refers to, in the negotiated encoding: never inside a UTF-16 surrogate pair or a UTF-8 multi-byte sequence. Positions past the end of a line or of the document aren't judged, since the spec lets clients clamp them. Splitting a grapheme cluster is lawful. |
| D2 | MUST | A `version` in `textDocument/publishDiagnostics` for an open document is one lspcheck sent for that URI before the notification was read: the version `didOpen` sent, and a later `didChange`'s. An older version is lawful, and so is none at all; `null` or a non-integer one is a type error for K2, not D2's finding. A publish the server may have written before it read the `didOpen` isn't judged. |
| D3 | MUST | After a `didChange`, positions refer to the changed text. lspcheck sends the change the advertised way: an incremental edit replaces a 4-byte character and adds a line, or the full text when the server asked for Full. |
| D4 | POLICY | A request about a closed document, and one about a URI that was never opened and doesn't exist, each get a response (any result or error), and the server keeps serving. |
| D5 | MUST | Lines are split at `\n`, `\r\n` and `\r`: positions in a document with CR LF and lone CR line endings fall on character boundaries of the lines the spec defines. |
| D6 | MUST | A `selectionRange` result has one entry per position, `result[i].range` contains `positions[i]`, and each `parent.range` contains its child's range. |

The checks share one scenario, `documents`. lspcheck initializes with client capabilities for folding ranges,
selection ranges, highlights, links, code lenses, pull diagnostics, inlay hints and formatting, and offers the usual
encodings (`utf-8`, `utf-32`, `utf-16`) unless the profile's [capabilities](#profiles-optional-toml) set others. The
negotiated encoding is the server's `positionEncoding`, or UTF-16 when it chose none. If the server doesn't ask for
`didOpen`, D1 is `SKIP`. Otherwise lspcheck saves document A as `doc.txt` in the workspace and opens it as `plaintext` at version 41. A's first line is six emoji, ` word `, six emoji: the start
and end of `word` land inside a character whichever way a server confuses UTF-8 bytes, UTF-16 units and code points.
Its other lines hold a combining mark, CJK characters, a ZWJ sequence, a flag and an ASCII line. lspcheck then sends
each request the server advertises (document symbols, folding ranges, links, code lenses, inlay hints, formatting,
pull diagnostics, and hover, highlights and selection ranges at positions in and around `word`), one at a time, each
bounded by `--timeout`, with every position counted in the negotiated encoding. It stops sending them after one goes
unanswered. Then it waits up to 3 s for diagnostics labelled with version 41.

lspcheck then reads the server's `textDocumentSync` kind (a number or `{change: n}`; absent or `0` means the server
takes no changes) and, when it takes them, sends one `didChange` to version 42: an incremental sync sends two content
changes, the first replacing the first emoji of the first line with four emoji (its range computed from lspcheck's own
text model in the negotiated encoding), the second inserting a line of ten emoji after it, so every later line moves
down one; a Full sync sends the whole changed text. lspcheck applies its own changes with its own text model to get
version 42, then sends the same requests again, with positions counted against version 42's text, one at a time, and
waits up to 3 s for diagnostics labelled with version 42. Then it closes document A with a `didClose` and sends
D4's requests: one advertised document request (preferably `documentSymbol`, otherwise `hover` at (0,0), otherwise
the first advertised of `foldingRange`, `documentHighlight` at (0,0) and `selectionRange` at (0,0)) about the closed
document, the same request about `missing.txt` in the workspace, which was never opened and doesn't exist, and a
plain `lspcheck/probe`, each sent alone and awaited by `--timeout`. If the server doesn't ask for `didOpen`, D1 to
D3 skip and D4 still runs, with the document never opened. Then it leaves.

Positions are found by a fixed table of where each reply and `publishDiagnostics` carries them, never by searching
for `line` and `character` (so a diagnostic's `data`, for instance, is never read). A `line` or `character` is read as
K2 reads a `uinteger`: a whole-valued JSON number from 0 to 2^31-1 in any spelling (`1`, `1.0`, `1e0`); anything else
isn't a position. D3, D5 and D6 read positions the same way. A position counts only when its URI
names the opened document, compared as written and then after percent-decoding and folding a drive letter's case. It
is judged when its line exists and its character is at most the line's length. It is *informative* when its line has
non-ASCII text before it, since only those can show encodings confused. A reply refers to the version current when its
request was sent or a later version sent before the reply was read. A diagnostics version label applies only to
positions about `params.uri`; related locations in other documents use unlabelled candidates. A labelled publish
refers to its version if lspcheck had sent it; unlabelled diagnostics may refer to any version sent before they were
read. A position is invalid only if it falls inside a character in every text it may refer to. The verdict is given
at the end, over everything read before `exit` was sent:

- **fail:** an invalid position. The detail names the first three, with where each was found and the counting that
  would have put it on a boundary (such as "on a boundary if counted in UTF-8 bytes"). That diagnosis is detail only.
  A failure seen stands even if evidence elsewhere is incomplete.
- **not-exercised:** the server chose UTF-32, where no offset can fall inside a character, or no informative position
  was judged and lspcheck missed nothing. The detail counts the positions seen, past the end of a line, on lines the document doesn't have, and in
  other documents. Positions past the end of a line that would fit counted another way are reported as a hint of that
  counting, which D1 can't prove.
- **error:** `initialize` failed, `didOpen` couldn't be sent, the server chose an encoding lspcheck didn't offer (L2's
  failure), or nothing failed but lspcheck missed something the server sent from the `didOpen` on (a frame it skipped
  or couldn't read, a server request it couldn't answer, or reading that stopped), which might have held positions.
- **pass:** otherwise, with the number of informative positions judged.

D2 is judged over the same window, by version instead of by position: a `publishDiagnostics` for the opened document
that carries an integer `version` must name one lspcheck sent for it before the notification was read, so a server
that labels with its own counter, or with one past the document's, fails; the detail gives the version read and the
versions sent before it. An older version is lawful. A notification without a version leaves D2 `N/E` with the
unversioned ones counted, and `null` or a non-integer `version` isn't judged here (K2's type check), nor is any URI
lspcheck didn't open.

D2 judges a publish only once lspcheck knows the server had read the document's `didOpen`. LSP sets no rule for the
version of a document the client hasn't opened, and a server that checks the workspace on startup may label a file's
diagnostics with a version of its own and write them before it reads the `didOpen`, though lspcheck reads them only
after it has begun writing it. The server reads its input in order, and lspcheck reads its output in order, so
lspcheck knows the `didOpen` was read once it has read, before the publish, either a publish about the document
labelled with a version lspcheck had sent for it (which the server could only have learnt from the `didOpen` or a
later `didChange`), or the answer to a request lspcheck began writing after the `didOpen`. A publish with a version
lspcheck had sent passes whenever it is read. One with another version read earlier is counted as one "that may
predate the server's reading of the document's didOpen", not judged; if every versioned publish is such a one, D2 is
`N/E`. So a server that labels its first publish after `didOpen` wrongly fails only on a later publish. Every early
exit that skips or voids D1 skips or voids D2 too, and a pass over missed evidence is `ERROR` for D2 as it is for D1.

D3 judges the positions that can only refer to the changed text, against version 42's text: replies to requests sent
after the change, and diagnostics labelled 42. A late reply to a request sent before the change, or unlabelled
diagnostics, may refer to version 41, so a position in them that is invalid is D1's finding, not D3's:

- **skip:** the server doesn't ask for `didOpen`, or it takes no changes (`textDocumentSync` absent or `0`), so no
  `didChange` is sent.
- **error:** the server registered `textDocument/didChange` or `didOpen` dynamically before the change (a
  `client/registerCapability` request whose `params.registrations` array has an entry whose `method` is one of
  those; lspcheck declares none, and a profile can't make it declare one, but it answers registrations with success, so the server may
  expect another sync kind); the `didChange` couldn't be sent; or nothing failed but lspcheck missed evidence the
  server sent from the change on.
- **fail:** a position read after the change is inside a character of version 42 in the negotiated encoding, on no
  boundary within its line of version 42 under any other encoding (UTF-8, UTF-16 or UTF-32), and on a boundary of an
  *alternative* text, counted in the negotiated encoding. The alternative texts are the text before the change (an
  ignored change, a stale snapshot, or the file read from disk) and, for an incremental sync, the change applied with
  its range counted in each other encoding. No reading of the changed text explains such a position, and a text the
  change should have produced does. The detail names the first few, each with the alternative it fits.
- **error:** a position is invalid after the change, but some other reading of the changed text explains it, or no
  alternative does: "can't tell a change-handling fault from a counting fault; see D1".
- **not-exercised:** the server chose UTF-32, where no offset can fall inside a character, or no informative position
  was judged after the change.
- **pass:** otherwise, with the number of informative positions judged after the change.

Valid positions before the change are never taken as proof that the server counts correctly, so they never blame the
change: a coincidence (code-point offsets that equal UTF-16 ones), an echo of a position lspcheck sent, or a server
that counts some positions one way and some another all look the same. In code points every in-line offset is a
boundary, so a change mishandled only on line 0 usually stays `ERROR` (D1 fails it); positions on the inserted line,
whose offsets in the old text run past its code-point length, are what separate an ignored change from a counting
fault.
Positions in every alternative text are counted in the negotiated encoding: a server that ignored the
change, or counted its range wrongly, still counts its positions as agreed.

D4 judges that a response comes, not what it says: any result or error is lawful, including real results read from
disk, and the content of a reply is never judged. D1 to D3 judge only what was read before lspcheck began sending
`didClose`: after it, the server may read the file from disk, whose text lspcheck doesn't track (another tool may
have changed it), so neither D4's replies nor later diagnostics are judged by them.

- **skip:** the server advertises none of `hoverProvider`, `documentSymbolProvider`, `foldingRangeProvider`,
  `documentHighlightProvider` or `selectionRangeProvider`.
- **fail:** any of the three requests goes unanswered within `--timeout`, unless missed evidence in that wait could
  have held the answer (then `error`, as for any windowed recheck). When the server's output ended instead, lspcheck
  waits up to `--exit-timeout` for its exit, and the detail names the exit status. A request lspcheck couldn't write
  fails too when it was written after the `didClose` reached the server in full: lspcheck waits up to
  `--exit-timeout`, as M1 does after a failed write, and an exit or closed output seen then is a server that didn't
  keep serving; the detail names it. With the document never opened, such a request is an `error`.
- **error:** the `didClose` couldn't be sent in full, or an earlier step left the session unable to send; a request
  couldn't be written and the server neither exited nor closed its output, lspcheck stopped reading its output, or
  lspcheck had withheld an answer at the written-bytes cap; or a D4 request went unanswered or couldn't be written
  when the server's latest requests before it had gone unanswered too (it had stopped answering before any document
  was closed, which says nothing about documents that aren't open). A server that answers again in between has
  recovered, and is judged as usual.
- **pass:** all three are answered. The detail records each outcome: result (null, empty, or non-empty) or the
  error code, for the closed document, the never-opened one, and the probe.

Before D4, lspcheck opens document B, `crlf.txt` at version 7: `x` ending in a lone `\r`, eight emoji ending in
`\r\n`, nine spaces and `word`, eight emoji, and eleven spaces and `name`, the last three ending in `\n`. It sends
the advertised requests with positions on `word` and `name`, waits for B's diagnostics, and closes B. Each wrong split
moves `word` onto an emoji line, at offsets 9 and 13: past the end of eight emoji in code points, and inside a
character in UTF-8 and UTF-16. So no counting of the spec's lines explains them. D5 is judged over what is about B
and was read while B was open:

- **skip:** as D1.
- **fail:** a position about B is inside a character of B under the spec's split, in the negotiated encoding; on no
  in-line boundary of B under the spec's split in any other encoding (UTF-8, UTF-16 or UTF-32); and on a boundary of
  B under a split the spec doesn't allow (`\n` only; `\n` and `\r\n` but no lone `\r`; `\r\n` as two breaks),
  counted in the negotiated encoding. The detail names every wrong split each position fits.
- **error:** a position about B is invalid, but that doesn't hold ("can't tell a line-splitting fault from a counting
  fault; see D1"); B's `didOpen` couldn't be sent; or nothing failed but evidence was missed while B was open.
- **not-exercised:** UTF-32, or no informative position about B.
- **pass:** otherwise.

The design's original rule (a), "D1's positions in LF-only document A were informative and all valid", is left out
for the reason D3 dropped its own: valid positions elsewhere never prove the server splits B's lines correctly.

D6 judges the `selectionRange` replies to the requests lspcheck sent about the open documents (A at 41 or 42, B at
7), read while each was open (the same windows D1 uses). A reply may describe any text D1's candidate rule allows: the
version current when its request was sent, or one sent before the reply was read, should a change have overtaken it.
The documents scenario keeps every text, so no candidate is evicted. The texts are used only to clamp. For example,
a request names column 9 of a ten-character line, a later edit shortens it to three, and a range ending at column 3
contains the position as clamped against that later text. For each reply with an array result, compared against the
request's own `positions`:

- **skip:** `selectionRangeProvider` isn't advertised, or no `didOpen` (as D1).
- **fail:** the array's length isn't the number of positions sent; a `result[i].range` doesn't contain `positions[i]`
  (start ≤ position ≤ end, comparing (line, character) pairs, after clamping each character to its line's length in
  the negotiated encoding); or a `parent.range` doesn't contain its child's range, anywhere up the chain. A
  containment fails only when it fails against every candidate text, each with its own clamping. A seen
  failure stands even when evidence is incomplete. The detail names the first few. When a containment comparison
  fails under the spec's split but succeeds on the same text under one of D5's three wrong splits, the detail names
  every such split as a hint. The verdict and counts are unchanged; LF-only document A never gets a hint because its
  wrong splits equal the spec's.
- **error:** no failure seen, but `incomplete_within` reports missed evidence in the window D1 uses, or a
  `selectionRange` request couldn't be answered: lspcheck couldn't send it, or the server's output had closed before
  its reply (the whole rest of a batch is cut off then). D6 doesn't pass on part of its evidence.
- **not-exercised:** no containment comparison could be made: no reply with an array result (only `null`, errors, or
  no reply), or only entries that are malformed or on lines the text doesn't have.
- **pass:** otherwise; the detail says how many replies and entries were judged.

A range on a line the text doesn't have is not judged (counted in the detail); a malformed entry (no `range`, not an
object, a `parent` that isn't an object, or a `line` or `character` that isn't a `uinteger` as D1 reads it) is not
judged here — it is a type error for
[K2](#capabilities-and-robustness) — but is counted.
The parent chain walk is bounded (1000 levels), and a chain cut short is counted.

Most language servers ignore a plain-text document, so expect D1 to be `N/E` for them; D2 needs
only one versioned publish for the document, so it is exercised wherever diagnostics are labelled. D4 runs wherever
a document request is advertised.

With `--mutate`, the [mutation scenario](source-mutations.md#verdict-rules) also judges D1, D2 and D6 about its seed
documents, as the profile's real source is mutated, and each check's two verdicts combine: a failure in either fails
it, and the detail names the scenario and case.

### Capabilities and robustness
| ID | Basis | Check |
|---|---|---|
| K1 | MUST | A request the server advertises, sent with valid parameters about an open document, isn't answered with MethodNotFound (-32601). |
| K2 | MUST | What the server sends validates against the LSP 3.17 [meta-model](../vendor/lsp-3.17/README.md): results of requests, and the params of its own requests and notifications. |
| R1 | POLICY | A well-framed body that isn't JSON gets ParseError `-32700` with id `null` or is ignored, and the server keeps serving. |
| R2 | POLICY | A request with parameters of the wrong types gets an error response (InvalidParams preferred), and the server keeps serving. |
| R3 | POLICY | A large document (default 4 MiB, configurable) is accepted or refused without the server failing, and it keeps serving. |
| R4 | POLICY | Unusual but valid request ids round-trip exactly: 0, negative, the 32-bit extremes, an empty string, a long string, a non-ASCII string. |

K1 runs in its own `capabilities` scenario. Advertising a capability declares that the server handles its request,
so answering that request with MethodNotFound contradicts the server's own initialize result. Any other error
(RequestFailed, ContentModified, InvalidParams for a position the server dislikes, or a code of its own) is lawful and
only noted in the detail. lspcheck initializes with client capabilities for every request below, merged under the
profile's [capabilities](#profiles-optional-toml), then takes the
document from the profile's [`[document]`](#profiles-optional-toml), or else writes its own, `lspcheck-k1.txt`, as
`plaintext`: identifier-like words on four lines. It reads the document's text from the workspace (a profile's
positions are checked again against it, in case the fixture changed since the profile was read; a mismatch is
`ERROR`) and opens it with `didOpen` at version 1, when the server asks for `didOpen` and at least one request is
about a document. A capability is advertised when its value is `true` or an object;
`semanticTokensProvider` (always an object) advertises `full` and `range` separately, and `renameProvider` advertises
`prepareRename` only with `prepareProvider: true`. For each advertised capability, in this order, K1 sends:

| Capability | Method | Params beyond `textDocument` |
|---|---|---|
| hoverProvider | textDocument/hover | position |
| definitionProvider | textDocument/definition | position |
| declarationProvider | textDocument/declaration | position |
| typeDefinitionProvider | textDocument/typeDefinition | position |
| implementationProvider | textDocument/implementation | position |
| referencesProvider | textDocument/references | position, `context: {includeDeclaration: true}` |
| documentHighlightProvider | textDocument/documentHighlight | position |
| signatureHelpProvider | textDocument/signatureHelp | position |
| completionProvider | textDocument/completion | position |
| renameProvider.prepareProvider | textDocument/prepareRename | position |
| renameProvider | textDocument/rename | position, `newName: "lspcheckRenamed"` |
| linkedEditingRangeProvider | textDocument/linkedEditingRange | position |
| callHierarchyProvider | textDocument/prepareCallHierarchy | position |
| typeHierarchyProvider | textDocument/prepareTypeHierarchy | position |
| monikerProvider | textDocument/moniker | position |
| selectionRangeProvider | textDocument/selectionRange | `positions`: all of them |
| documentSymbolProvider | textDocument/documentSymbol | — |
| foldingRangeProvider | textDocument/foldingRange | — |
| codeLensProvider | textDocument/codeLens | — |
| documentLinkProvider | textDocument/documentLink | — |
| colorProvider | textDocument/documentColor | — |
| diagnosticProvider | textDocument/diagnostic | — |
| documentFormattingProvider | textDocument/formatting | `options: {tabSize: 4, insertSpaces: true}` |
| documentRangeFormattingProvider | textDocument/rangeFormatting | the whole document's range, options |
| codeActionProvider | textDocument/codeAction | the whole document's range, `context: {diagnostics: []}` |
| inlayHintProvider | textDocument/inlayHint | the whole document's range |
| semanticTokensProvider.full | textDocument/semanticTokens/full | — |
| semanticTokensProvider.range | textDocument/semanticTokens/range | the whole document's range |
| workspaceSymbolProvider | workspace/symbol | `{query: ""}` (no `textDocument`) |

A position request is sent once at each position: the profile's (at most five), or else one character into each of
the first three identifier-like tokens (`[A-Za-z_][A-Za-z0-9_]*`, matched leftmost first) of the document, or its
start when it has none. Positions are counted in the negotiated encoding (the server's `positionEncoding`, or
UTF-16), and the whole document's range ends at the end of its last line (the empty line after a final newline).
K1 doesn't send `workspace/executeCommand`, `willSaveWaitUntil`, `onTypeFormatting` or `inlineValue`: they need a
command, a save, a trigger character or a stopped debugger, which K1 can't set up faithfully. Nor does it send the
requests that take an item from an earlier answer: `callHierarchy/incomingCalls` and `outgoingCalls`,
`typeHierarchy/supertypes` and `subtypes`, and the `*/resolve` requests (completion items, code lenses, document
links, inlay hints, workspace symbols, code actions). lspcheck can't establish that an item the server produced is
a valid param (its URIs, its positions in the document's text and encoding, fields that depend on capabilities the
client didn't offer), so a MethodNotFound answer to an echoed item can't be told from an InvalidParams one sent with
the wrong code. And extra requests in K1's session can cost evidence it otherwise collects at shutdown (a server
that crashes on one never sends a reply it was holding). A future version could send them only in a separate,
opt-in server start, without a verdict until items can be checked against the document and the negotiated
capabilities. ([PR #62](https://github.com/SaltedTan/lspcheck/pull/62) tried and was closed after five review
rounds.)

Two things keep a request about the document from being sent, and the detail names them: a server that doesn't ask
for `didOpen` has no open document to be asked about (only `workspace/symbol` is sent), and a static registration's
`documentSelector` that doesn't select the document. A filter selects it when its `language` (if any) is the
document's language id and its `scheme` (if any) is `file`; a filter with a glob `pattern`, or for notebooks, isn't
evaluated and doesn't select it.

The requests are sent one at a time, each waiting up to `--timeout` for its reply. After one goes unanswered, the
remaining requests are sent without waiting for each reply. Only a delivery failure stops sending (the detail
lists the requests left unsent). LSP sets no deadline for a response, so a wait that ends is not evidence against
the server: after sending the requests, the scenario shuts the server down gracefully (`shutdown`, then `exit`),
answering the server's requests on the way. Once session cleanup has drained the final stdout, K1 judges every
request by its matched response, including replies read during shutdown or the final drain. A MethodNotFound reply
counts when its id equals the request's exactly and it was read at or after the request was sent, even after another
response with that id (the duplicate is J2's).

A server may withdraw a capability with `client/unregisterCapability`, and register it again, perhaps for other
documents, with `client/registerCapability`, when the client declared that feature's `dynamicRegistration` (which
lspcheck's own capabilities don't, but a profile's may). lspcheck acknowledges these requests and still sends K1's.
It doesn't track which registrations are in force: ids, document selectors, replacements and withdrawals in output it
didn't see can't be followed soundly one case at a time. So the first MethodNotFound for a request is not judged
when, before it was read, either:

- lspcheck had read a `client/registerCapability` or `client/unregisterCapability` entry whose `method` is the
  request's registration method (the meta-model's `registrationMethod`, such as `textDocument/semanticTokens` for both
  semantic tokens requests; rename's for `textDocument/prepareRename`, whose capability is rename's
  `prepareProvider`; otherwise the request's own method), whatever its id or options; or
- the client capabilities sent declared `dynamicRegistration: true` for the request's capability, and lspcheck
  missed output (a frame it skipped or couldn't read, or inspection that stopped) between the scenario's initialize
  answer and the MethodNotFound.

An `id` in a capability's options in the initialize result plays no part. The detail names each such request and why.
A registration counts once lspcheck has read it, whether or not its acknowledgement got through: it is the server's
act, not lspcheck's. When no request is left to judge, K1 is `N/E`; otherwise it is judged on the rest as usual. The
mutation scenario's K1 does the same, and is `N/E` there when excused requests are all it has; output lspcheck
missed then doesn't make it `ERROR`, since a MethodNotFound hidden there would be excused too. This accepts two
residuals: a server that sends a stray registration or unregistration for a method, then wrongly answers it with
MethodNotFound, isn't failed; and a withdrawal sent just after the MethodNotFound, in a frame lspcheck skips that
began in the same read, excuses it (`N/E`, not `fail`), since lspcheck can't tell which came first.

For either a failure or an error, the detail names every unanswered request. It gives the delivery failure's cause
(including the server's exit status when observed) once, on the request lspcheck couldn't send, then lists the
remaining requests in a single `not sent after that` note.

- **fail:** a request was answered with an error whose code is -32601. The detail names each such request (method
  and position). This is seen evidence and stands whatever happened to the other requests.
- **error:** initialize didn't succeed, the server chose an encoding lspcheck didn't offer (see L2), the document
  couldn't be written, read or opened (`didOpen` not delivered), or a request couldn't be delivered. A delivered
  request with no response by the end of the session is also `ERROR` (`no response to <method> at <position> by the
  end of the session, so K1 couldn't judge it`), unless another request got -32601, which fails K1. So is a run that
  would pass when lspcheck missed some of the server's output after K1's first request was sent (a frame skipped over
  `--max-frame-mib`, one it couldn't read, or reading that stopped, as when stdout stayed open after cleanup), since
  that output may have held a -32601 for one of its requests, even a duplicate; output missed earlier can't have, and
  leaves K1's verdict alone. With `--mutate`, the same holds for the mutation scenario's K1 requests.
- **not-exercised:** the initialize result has no capabilities object, or the server advertises none of the requests
  above, or all advertised requests were excluded by the `didOpen` or selector rules (the detail says why).
- **pass:** every request selected for delivery was answered with a result or another error by the end of the
  session. The detail counts the requests and methods, and lists the other errors by code with the requests that
  got them.

Responses to K1's requests are judged by J1, J2 and J5 like any other, and the scenario's input is all well formed,
so it is included in J3. K1 judges only the error code, never a result's content. With `--mutate`, a MethodNotFound
to a request about a mutated document also [fails K1](source-mutations.md#verdict-rules).

K2 is judged across every scenario, like J5, over every message lspcheck read. Its validator runs only when K2 is
selected and not skipped by the profile. Its types come from `metaModel.json`
for LSP 3.17, vendored unmodified from microsoft/language-server-protocol under CC BY 4.0 (see
[its README](../vendor/lsp-3.17/README.md)) and parsed once. What is judged:

- the `result` of a success response that matches, by exact id, a request lspcheck sent for a method the meta-model
  defines, against that request's `result` type, including subsequent responses with that id (J2 also judges the
  duplication). Error responses are J5's. `shutdown`'s result is L4's, so one bug
  doesn't fail two checks;
- the `params` of a request or notification the server sent whose method the meta-model defines for the server to
  send (direction `serverToClient` or `both`), against its `params` type. Absent `params` where the meta-model gives
  them a type are a violation (an absent value isn't of that type); where it gives none, `params` aren't judged.

Not judged: methods the meta-model doesn't have (including custom methods), definitions marked `proposed`
(requests, notifications, structures, enumerations, type aliases and properties), the replies to lspcheck's
unknown-method probes, and frames lspcheck couldn't read (F1's).

A value is of a type when:

- **base types:** `integer` is a whole-valued JSON number from -2^31 to 2^31-1, including decimal and exponent
  spellings such as `41.0` and `4.1e1`; `uinteger` one from 0 to 2^31-1; `decimal` any number; `string`, `boolean`
  and `null` as named. Zero is exactly zero regardless of its exponent, including `0e9223372036854775808`.
  `URI`, `DocumentUri` and `RegExp` are strings, whose syntax isn't judged.
- **references** name a structure, an enumeration or a type alias (the names are unique across the three).
- **structures** and structure literals: a JSON object in which every property that isn't optional, including those
  from `extends` and `mixins` (recursively; a structure's own property replaces an inherited one of the same name), is
  present and of its type. An optional property may be absent, but if present must be of its type, so `null` is a
  violation unless the type admits `null`. Properties the type doesn't name are lawful (LSP is structurally typed, and
  servers add extensions).
- **enumerations:** the value has the enumeration's base type and is one of its values, or any value of that type when
  the enumeration `supportsCustomValues` (such as `CodeActionKind` and `FoldingRangeKind`). `SymbolKind`, `SymbolTag`,
  `CompletionItemKind`, `CompletionItemTag` and `DiagnosticTag` are treated the same way, although the meta-model
  doesn't mark them: the specification tells clients to handle unknown tags gracefully and to fall back to a default for
  a kind outside their `valueSet`, and servers send later versions' values and their own (clangd's symbol tags 8 and
  up). These five still require `uinteger` as defined above: `null`, strings, negative and fractional numbers still
  fail. Every other closed enumeration, including `MessageType` and `DiagnosticSeverity`, stays strict.
- **arrays:** every item is of the element type; **tuples:** exactly as many items as types, each of its type;
  **maps:** a JSON object whose values are of the value type (keys are JSON strings, so a key is judged only when the
  key type is a string enumeration); **and:** every type; **or:** at least one; **string, integer and boolean
  literals:** exactly that value.

The work is bounded: validation allows 5,000,000 (value, type) steps per message and 50,000,000 across the run. These
are lspcheck's limits, not protocol rules, so exhausting a budget never fails K2 by itself. Violations established
before exhaustion still count. An `or` fails only when every alternative is established to fail; if none succeeds
and any is left undecided, the union is inconclusive. A message that exhausts its budget without an established
violation isn't judged; the detail counts per-message and per-run exclusions separately.
Nesting is bounded by the JSON parser's limit (values nested 128 deep aren't read), and validation runs on a thread
with a 64 MiB stack, enough for the deepest values the parser accepts in a debug build too (Windows gives its main
thread only 1 MiB).
Diagnostic paths and value previews are each at most 60 characters followed by `…` when shortened. Paths inspect
bounded key prefixes, so even a large key in a discarded union alternative is never copied
or escaped in full.

- **fail:** at least one violation was seen. The detail gives the count and names the first five that differ, each
  with its scenario and time, the method, whether it is a result or params, a path (`result.contents.kind`), what the
  meta-model requires there (`MarkupKind: "plaintext" | "markdown"`, `Position`, `uinteger (a whole number from 0 to
  2147483647)`, …) and the value found, shortened without traversing the rest of the value. For an `or` nothing matched,
  it names the alternatives. It also names a failure deeper than the union (through nested `or`s too) when one
  alternative got deepest, when all alternatives tied for deepest agree on the full path, requirement and displayed
  value, or when exactly one of those tied alternatives has strictly fewer violations than the others and no
  alternative's validation exhausted its budget. Partial counts cannot select the fewest-violation alternative.
  Otherwise it names no closest failure. A violation seen stands even if other frames couldn't be read.
- **error:** no violation was seen, but a frame couldn't be read anywhere (as for J5: it might have held a message K2
  judges), lspcheck's inspection of the output was cut short, no scenario could start the server, or lspcheck
  couldn't start the thread that validates.
- **not-exercised:** nothing was validated: the server sent no in-scope typed value, or every such value exceeded a
  validation budget (the detail counts these exclusions).
- **pass:** otherwise. The detail counts the results, server requests and notifications validated, and any not judged
  because of a validation budget.

R1 runs in `not-json` after initialization. It writes one complete frame whose body is not JSON, then sends a plain
request. An ignored body is lawful. The body has no id, so only a response with `id: null` can answer it: one
with another error code than `-32700` (ParseError), or a result, fails R1. An unmatched response with another id is a
duplicate or unasked reply, which J2 judges, not R1. Both the response verdict and
ParseError count use unmatched response occurrences read from the start of the malformed-body write until lspcheck
sends `exit` after a graceful shutdown (or gives up on `shutdown`), so a late reply to the body counts; earlier and
later reads are excluded, and a frame lspcheck missed in that time makes a pass `ERROR`. Only a response read before
lspcheck begins writing `shutdown`, once it has answered what the server asked meanwhile, can fail R1: one with id null and another code read after that may be the server's error
about `shutdown`, so it makes R1 `ERROR`. A ParseError read then still counts as the body's reply. The plain request must be
answered within its own wait. An exit before the answer or an unanswered delivered request
fails; missing answers become `ERROR` when evidence from the start of the probe write through the end of its wait
is incomplete. Output skipped before the probe write cannot have held its answer. An exit while a
delivered probe is pending preserves that probe's wait window, ending before shutdown or cleanup. Once the probe
is answered, a later exit does not fail R1. Incomplete delivery of the malformed body is `ERROR`; an undeliverable
probe is also `ERROR` unless an observed exit establishes a failure. J2 doesn't attribute null-id errors to a
request, J5 validates their envelope, and this deliberately malformed-input scenario is excluded from J3.
After a failed probe, R1 waits up to `--exit-timeout` for the server to exit before attempting shutdown: a closed
stdin can precede the process's exit status, especially on Windows.

R3 runs in `large-document` after initialization. It writes `lspcheck-large.txt` into the scenario workspace and
opens it as `plaintext`. The [robustness guide](running-checks.md#robustness) documents the size option and default. Once the full `didOpen` is
delivered, lspcheck sends a plain request and waits up to `--startup-timeout`. The server may accept or refuse the
document; it must answer the probe. An incomplete `didOpen` is `ERROR`. A probe lspcheck couldn't deliver is also
`ERROR` unless an observed exit establishes a failure. A delivered probe that goes unanswered fails only when
lspcheck saw complete evidence during its wait, whether or not the server exits; output missed afterwards, while
lspcheck waits for an exit, can't have held the answer. Once the probe is answered, a later exit
does not fail R3. As with R1, a failed probe allows up to `--exit-timeout` to observe an exit before shutdown.

R4 runs in the separate `odd-ids` scenario after initialization. It sends `lspcheck/probe` with each of these ids,
one at a time: `0`, `-1`, `2147483647`, `-2147483648`, `""`, a 1000-character ASCII string, `"é中😀𝄞"` and
`"7"`. Each request waits for a response or its deadline before the next is sent; a closed output stream or a failed
write stops the sequence. It passes only when every request gets a response with its exact id (a result or an error is
acceptable). A message with the id but no well-formed outcome doesn't count, and the wait goes on past it until the
request's deadline (see [JSON-RPC correlation](#json-rpc-correlation)); only a response read once the request was
registered can answer it. Only delivered requests with no exact-id response can fail R4. The detail names unanswered
ids, the unmatched response ids seen as likely mangled ids, and any unanswered id that got such a message; long
strings are truncated. An answer R4 took after a message with only its id is unmatched in the session but carries the
exact id, so it alone isn't listed; other unmatched responses with that id still are. Each unanswered request
retains its own wait window for the evidence recheck after cleanup; any fully inspected window establishes a
failure. The detail then lists as unanswered only the ids whose windows were fully inspected, and the others as
possibly answered unseen, with why. If every such window has incomplete evidence, the verdict is `ERROR`. Initialization or delivery failure is also `ERROR`
unless an earlier delivered request establishes a failure. J1 and J2 independently judge mismatched ids under their
`MUST` rules. Numeric ids stay within LSP 3.17's signed 32-bit range, so `2^53` is deliberately excluded.

R2 runs in its own `wrong-params` scenario so a server crash cannot contaminate other checks. From the initialize
capabilities it selects the first advertised method among hover, definition, document symbols and workspace symbols.
It sends the corresponding method with a number where an object or string is required. After an error response,
it sends a plain probe; a response to that probe passes. `InvalidParams` is preferred but any error code passes
when the initial response satisfies [J5's envelope rules](#json-rpc-correlation).
A result or malformed response, no response to a delivered request, or a server that stops serving fails R2;
missing replies become `ERROR` when lspcheck missed output during that request's wait. This also applies when
the server exits while the delivered follow-up probe is pending: its wait window ends when the reply wait ends,
before waiting for process exit or cleanup. Initialization or delivery failure is
`ERROR`. If none of those capabilities is advertised, R2 is not exercised. The well-formed `wrong-params`,
`large-document` and `odd-ids` scenarios are included in [J3 judging](#json-rpc-correlation); `not-json` is not.

After successful initialization, all four robustness scenarios and `capabilities` attempt a bounded
`shutdown`/`exit` exchange before cleanup. This lets lawful output still in flight finish and lets L9 observe descendants that outlive the server.

### Mutation
| ID | Basis | Check |
|---|---|---|
| M1 | POLICY | The server doesn't exit, or close its output, while its source is mutated or being restored. |
| M2 | POLICY | Every request about a mutated document gets a response (any result or error) within `--timeout`. |
| M3 | POLICY | Once the clean text is restored, the server's answers about it return to those it gave before the mutations. |

These belong to the opt-in `mutation` scenario of [seeded source mutation](source-mutations.md), which owns their
verdict rules, scenario selection and implementation status. See [source mutation](running-checks.md#source-mutation) for usage.

With `--mutate --minimize`, lspcheck finishes ordinary isolation first, then tries to shorten one
case. It reuses the mutation scenario with a subset of the original edits and requests. Each trial
runs in a fresh workspace. Only the main run contributes to checks, comparison inputs and baselines.
The [matching rules and budgets](source-mutations.md#step-8) also apply to the three confirmations.

## Profiles (optional TOML)
The [profile guide](profiles.md) covers the TOML fields, command and timeout precedence, path rules and examples.
This section describes the implementation in `src/profile.rs`. The documents scenario still uses its [plain-text probe documents](#documents-and-positions).
The [mutation schema](source-mutations.md#profile-schema) defines seed selection.
The [example profile catalogue](../examples/profiles/README.md) lists the available
servers and their prerequisites; the [stock-server matrix](../ci/stock-servers/README.md) documents which it runs.

- **Parsing.** Serde's `deny_unknown_fields` enforces the accepted keys. TOML parsing errors include a line, column
  and the offending line; validation errors name the relevant key. Duration quantities must be non-negative whole
  numbers. The profile is validated before any scenario starts. The timeout flags are optional in clap, so defaults
  can be applied after merging with the profile.
- **Workspace validation.** Each scenario's `rootUri` and `workspaceFolders` point to its populated temporary
  workspace. The copy rechecks the fixture root and each entry without following symbolic links, because the
  fixture may have changed since validation. Inline files replace copied destinations before writing, so even a
  read-only fixture file can be overridden; replacements use default file creation permissions. Command arguments
  are passed as written.
  An inline file that needs a directory where the fixture or another inline file has a file, or that names a fixture
  directory, is refused.
- **lspcheck's own files.** `checks::OWN_FILES` enforces the reserved top-level names listed in the README.
  These include R3's `lspcheck-large.txt` and K1's `lspcheck-k1.txt`. Deeper paths such as `src/doc.txt` are the profile's.
- **`initialization_options`** is any TOML value, converted to JSON (a date or time becomes its TOML spelling; NaN or
  an infinite float is an error), and sent as `initializationOptions` in every initialize lspcheck sends: each
  scenario's, L3's second one and the pre-initialize scenario's. Absent, the field is omitted as before.
- **`[client.capabilities]`** (a table) is converted to JSON by the same rules as `initialization_options`, and
  merged into the client capabilities of every initialize lspcheck sends (each scenario's, L3's second one, the
  pre-initialize scenario's, and the mutation scenario's, isolated reruns included) as an RFC 7386 JSON Merge Patch
  applied last: objects merge key by key, and arrays and scalars replace lspcheck's. lspcheck's own capabilities,
  and the documents and capabilities scenarios' additions, stay where the profile is silent.
  `[client].remove_capabilities` is a list of dot-separated paths into those capabilities. Each path is removed from
  lspcheck's own set before the table is merged, so naming a path in both sends the profile's value there, and a path
  absent from a set removes nothing. Removing the last key of an object leaves the object empty. An entry that is
  empty, has an empty part, or names no capability in any set lspcheck sends is a usage error. Both steps happen in
  `checks::profile_capabilities`,
  called by `Ctx::with_profile` (where `initializationOptions` is added) and by the validation below, so what is
  validated is what is sent. A string, such as the placeholder `"default"` once documented here, is refused with a
  message showing the table form. Before any scenario runs, lspcheck refuses:
  - `textDocument.synchronization.dynamicRegistration = true`: lspcheck doesn't follow sync registrations, so a
    server that registered another sync kind would get changes it doesn't expect, and D1, D3 and the mutation checks
    would judge text the server never had.
  - a `general.positionEncodings` entry other than `utf-8`, `utf-16` or `utf-32`, which lspcheck can't count
    positions in. An empty array is allowed: only UTF-16 is then lawful.
  - a set that isn't of the meta-model's `ClientCapabilities` type, after removals and merges, for each distinct
    set (the base, the documents scenario's, and the one the capabilities and mutation scenarios share). This runs
    when only `remove_capabilities` is given too. The error names the path, what is required there, and the scenarios
    whose initialize it affects. A partial structure can be whole on top of one set and missing required fields on
    another (`textDocument.semanticTokens.formats` alone, for instance).

  A key the 3.17 meta-model doesn't name is sent anyway, and lspcheck warns once per key on stderr; real editors send
  3.18 and proposed keys. The search follows structures, structure literals and type aliases, not `or` types, arrays
  or `LSPAny` (so not `experimental`). Other dynamic registrations are allowed: a server may then register a feature
  instead of advertising it, which costs K1 and D coverage, never a verdict. With `workspace.workspaceFolders =
  false` or absent (including removed), lspcheck sends no `workspaceFolders` param, so the initialize doesn't
  contradict itself; `rootUri` and `rootPath` still name the workspace. It answers server requests the same way
  whatever was advertised; every such
  answer stays lawful. Transcripts record the merged `initialize`, so a replay
  sends it again unchanged.
- **`configuration`** (a table). Each `workspace/configuration` item is answered by looking up its `section` as a
  dot-separated path into the table (`"gopls"` gives the `gopls` table, `"gopls.staticcheck"` gives `false`); an item
  without a section, or with a null or empty one, gets the whole table; a path that leads nowhere, or another
  non-string section, gets `null`. Without it, each item gets `null` as before. When it is given, lspcheck also sends
  `workspace/didChangeConfiguration` with `{"settings": <configuration>}` right after `initialized`, before the
  scenario's first request (some servers read settings only that way). That is one more notification after
  `initialized`: J3 already counts any id-less response after `initialized` as answering a notification, and C3's
  attribution reads it as one of the notifications it can't tell apart from `initialized` (`error`, not `fail`). The
  pre-initialize scenario's own `didChangeConfiguration` before initialize is unchanged.
- **`[document]`** names the document [K1](#capabilities-and-robustness) asks about: `path` (required) is a file the
  profile's workspace provides, from the fixture or inline (`/`-separated, the same name rules), whose content must
  be UTF-8 (an inline file's text replaces a fixture file's); `language_id` (required, not blank) is its `didOpen`
  language id; `positions` (optional, one to five) are `"LINE:COLUMN"` strings, both from 1, the column counted in
  Unicode code points, each on a line the document has (the spec's line split, so the empty line after a final
  newline counts) and at most one past the line's last character. Each is converted to the negotiated encoding when
  sent. Without `positions`, K1 uses identifier-like tokens of the document; without `[document]`, its own
  `lspcheck-k1.txt`.
- **`allow.descendants`.** L9 doesn't fail for a leftover process whose name (as lspcheck reports it: on Linux the
  kernel's command name, at most 15 bytes) is in the list. On Windows the name includes the extension, omits the
  directory and ignores ASCII case. A `PASS` detail names what was allowed, per scenario; a
  leftover not on the list fails as before, and the detail of that failure names the allowed ones too.
- **`allow.skip`.** Each entry needs an `id` in the catalogue and a non-empty `reason`; an id listed twice is an
  error. A skipped check reports `SKIP` with `skipped by the profile: <reason>` and doesn't affect the exit status. A
  scenario other than [mutation](#mutation) runs when one of its checks, a cross-cutting check, or L2 is wanted (by
  `--only`) and not skipped, and then runs whole, as without the skips, so no other verdict changes; a skipped
  check's verdict is replaced at the end. A
  scenario whose checks are all skipped or unselected doesn't run (when no cross-cutting check needs it), and its
  skipped checks are still reported.
- **Reports.** The JSON report gains a top-level `"profile"` (the path as given, or `null`); the schema id is
  unchanged. The terminal header line includes `— profile PATH` when one is used.
- **Replay.** A transcript's workspace line records the files at the workspace's top (as before) and every file the
  profile put there, nested ones named with `/`. Text files remain JSON strings; binary files are objects with
  `"encoding":"base64"` and a `"data"` string in the standard base64 alphabet. An optional `"directories"` array
  preserves fixture directories, including empty ones. An optional `"file_modes"` object maps file names to numeric
  Unix read, write and execute permission bits (0 through 511); replay restores them on Unix after writing each
  file. Other platforms ignore these modes. Names must match recorded files; privileged mode bits are refused.
  Old transcripts without these additions still replay with default file permissions.
  Replay validates portable names and consistent ASCII case in every shared path component across recorded files
  and directories before writing. There is no size limit. A `{"dir":"meta","configuration":…}`
  line records the settings, and replay answers `workspace/configuration` from it. `initializationOptions` and the
  `didChangeConfiguration` are in the recorded bytes. Replay's own timeouts are still its flags; it doesn't read
  profiles.
- The [usage guide](running-checks.md#source-mutation) shows how to run a mutation case.
  The [mutation reference](source-mutations.md#profile-schema) defines how lspcheck validates `[mutation]`.

## Report
- `lspcheck profile list` and `profile show NAME` use the [TOML examples embedded at build time](../src/bundled_profiles.rs).
  `lspcheck explain ID` combines the check catalogue with [investigation advice](../src/explain.rs).
  These lookups run before profile loading, workspace creation or server startup.
- `--progress` reports the current scenario and total on stderr before each launch attempt.
  The runner uses the same plan for counting and execution. Skipped scenarios have no progress
  entry. Extra sessions for isolation and minimisation stay within the mutation scenario.
- For server runs, `--brief` hides `PASS`, `SKIP` and `N/E` rows in the terminal. Counts, mutation
  evidence, saved reports and exit status still use the full selection. If no session started
  and every attempt failed for the same reason, the terminal shows one workspace or launch
  error in place of the dependent `ERROR` rows. If the lifecycle scenario stopped at `initialize`,
  the terminal can explain why J4, L4 or L6 couldn't run even when L2 was omitted or skipped.
  This context stays separate from the verdicts.
- [`lspcheck baseline REFERENCE.json --output BASELINE.json`](portable-baselines.md) projects a reviewed
  report into `lspcheck-baseline-v1`. The [exporter](../src/compare/baseline.rs) checks the local version
  and catalogue, validates the public settings and rejects errors and interrupted runs. It publishes a
  complete file at a new path. With `--confirm`, it validates each additional full report and requires
  the same recorded setup and evidence in catalogue order before discarding private fields.
  It compares one repeat at a time and stops at the first difference. The portable reader rejects
  unexpected fields even in nested objects.
- [`lspcheck compare [OPTIONS] BASELINE.json CURRENT.json`](regression-comparison.md) reads a full report
  or portable baseline and a full current report offline before any server or runtime setup.
  [The comparator](../src/compare.rs) validates the recorded
  versions, check IDs, bases and mutation plans. It matches verdicts by ID and reports new failures,
  fixes and lost coverage in report order. Its exit status counts only new failures and blocks incomplete
  comparisons. The terminal, [`--json` and `--markdown`](regression-comparison.md#saving-a-comparison)
  share one classification of every ID. For a first failure they show all recorded causes.
  For a repeated failure they show only codes absent from the baseline when both runs recorded causes.
  The comparison JSON has its own schema. The server report schema and the stock-server matrix's
  exact comparison stay independent of this command.
  [Run settings](../src/compare/inputs.rs) come from the effective configuration after resolving defaults
  and overrides. Their [warnings](regression-comparison.md#run-settings) are advisory. See the
  [release measurements](comparison-inputs.md) for changes that can occur on the same server binary.
  D1, D3 and D5 keep the method alongside each invalid position. D1 collects methods from the
  documents and mutation scenarios. D3 and D5 use the same positions for their verdicts and
  causes, excluding positions that a counting fault could explain. Only public method names
  enter the cause list. The comparison checks mutation-only methods against the recorded
  request filter when available.
  D4 records the first unsuccessful request. If the process exits or closes its output on
  `didClose`, the next write may succeed or fail. Both paths record `closed:server-lost` when
  D4 fails. A child can keep the pipe open, so D4 checks for an available exit status at timeout.
  D6 collects all observed count and containment violations across the documents and mutation
  scenarios, including findings beyond the examples shown in the detail. If the text has been
  evicted, only the entry count can contribute a cause.
  F1 records each distinct kind of framing problem across all scenarios. A frame that cleanup
  may have cut short contributes no cause.
  J2 collects every unmatched reply it blames. An early reply remains early even if the request
  gets a separate answer later. J5 inspects all independent fields of each rejected envelope.
  J4 and L5 distinguish a wrong reply from an unanswered request. Each J4 cause identifies the
  ordinary or `$/` request. L1 can also record a reply to the notification independently of the
  request's outcome. L3 distinguishes the second `initialize` from the plain request that
  follows a valid error. L4 records a premature exit only after a valid reply and a confirmed
  process exit. L6 and L7 each record a wrong exit status or a process still running after
  the deadline. If the final evidence makes the timeout inconclusive, the cause is discarded.
  R1 can record a wrong reply to the malformed body and a failure to
  serve the next request in the same run. R2 records a single cause. It only sends the plain
  probe after a well-formed error. If stdout closes, R2 waits up to `--exit-timeout` for the
  process status without extending the reply window. If a request times out, R2 checks for an
  exit status already available because a child may still have stdout open.
  A missing reply counts only after the session ends and lspcheck knows it inspected the whole
  wait for that request. A wrong reply seen directly stands even if another reply could have been missed.
  R4 applies that rule to each delivered request separately. Codes name the fixed probes,
  so a response ID provided by the server never becomes a cause.
  K1 collects distinct methods from the final request outcomes, after late replies and possible
  withdrawals have been considered. It combines failures from the capabilities and mutation scenarios.
  Only the capabilities scenario supplies method coverage. The mutation scenario samples requests,
  so a later pass on the original document cannot confirm a fix for a failure during mutation.
  With `--require-k1-coverage`, the comparator marks a run incomplete if it lacks a nonempty K1
  method list or the current list omits a baseline method. It keeps the check's own verdict and
  comparison result, including any new failure that takes precedence over incomplete coverage.
  K2 records the role and method of each message with a validation failure before limiting the examples
  shown in its detail. The comparator accepts only defined rule names, K1 methods from the probe table
  and K2 methods from the vendored model. It never compares or reproduces the free-form detail.
- Terminal summary in catalogue order, with counts and a line per check.
- `--json`: a versioned report; `json_report` and `SCHEMA` in [src/report.rs](../src/report.rs) define its fields and
  schema identifier.
- `--junit`: JUnit XML for CI test tabs, one testsuite per represented check area in catalogue order with counts and a
  testcase per check. Every failed check is a `<failure>`, carrying its basis (`MUST`, `SHOULD` or `POLICY`) in `type`
  and its detail, specification link and transcript reference (when recorded) in the
  body; an error is an `<error>`, and skip and not-exercised are `<skipped>`. JUnit has no severity, so the process
  exit status, not the XML, applies `--strict`. It has no time or timestamp attributes; check details can still
  vary between runs (some name the milliseconds at which evidence was seen).
  Text and attributes use XML 1.0 escaping: illegal characters become U+FFFD, and attribute LF, CR and tab characters
  become numeric character references (`&#10;`, `&#13;`, `&#9;`) to preserve arbitrary server text.
- `--markdown`: a heading with pass/fail counts, the server command in a backtick-safe code span,
  the terminal report's counts line, and a table with failures
  and errors first and every cell escaped for Markdown (including literal ampersands and tildes), then the transcript
  paths of failed or errored checks. Code spans display CR/LF as `\r`/`\n` so commands and paths stay within one paragraph.
- Terminal, JUnit and Markdown evidence references use `transcript: PATH` for per-scenario failures and errors, and
  `transcripts: DIR` for cross-cutting failures and errors, using the shared parent of the recorded scenario paths.
- For mutation runs, see the [stderr advisory](source-mutations.md#bounds) and
  [server message summary](source-mutations.md#reports-transcripts-and-reproduction).
- With `--minimize`, the terminal, Markdown and JSON reports include a [minimisation summary](source-mutations.md#step-8)
  when the mutation run reached isolation. Only the last confirmed smaller session gets an additional transcript.
- `--transcripts DIR`: one JSONL per recorded session with direction, monotonic timestamp, raw bytes (base64 when not UTF-8),
  how the reader split them into frames, and stderr. Each file includes a meta line naming the workspace and the
  files it held, so a replay can recreate it. Each event takes a sequence number from a process-wide atomic counter:
  each write piece reserves one before its first byte, and a read takes one when recorded. `Session::finish` sorts
  events by this number once; serialization preserves that order. Successful writes are appended after flushing,
  so this keeps a reply read during that flush after the request it answers, even with the same timestamp.
- `lspcheck replay TRANSCRIPT -- SERVER`: re-runs one recorded session against a server. It recreates the recorded
  workspace (refusing a non-empty or symlink path; preserving an existing empty directory), re-sends every client write
  in order (gaps under 200 ms kept as pauses), and answers server-to-client requests with the same auto-answers a live run
  uses, with a profile's recorded settings for `workspace/configuration`. It reports each request's outcome against the recorded one (result / error code / no reply), the exit status
  recorded versus now, and how many server-to-client requests were answered. An outcome is the first response with
  the request's id read after the write holding the request's last byte began, before the id was next sent and before
  lspcheck began stopping the server; both runs are matched the same way. It judges no check: the summary says to
  run `lspcheck --only ID` to judge. `--transcript FILE` writes the replay's own transcript without overwriting an
  existing path. Transcripts without a workspace line replay in the current directory with a note. The transcript
  includes `{"dir":"meta","event":"stdin closed"}` when lspcheck closes stdin. Exit 0 when the replay ran, 2 for usage
  errors and unreadable transcripts.

## Architecture
Single crate, `src/` modules:
- `transport`: incremental frame reader over raw bytes (records everything, bounded frame size, typed framing
  errors), frame writer able to split or coalesce on purpose.
- `process`: spawn with a dedicated process group on Unix. On Windows lspcheck puts itself in a job object that ends
  every process in it once lspcheck is gone; the server and its descendants inherit it. On Unix a small sentinel process
  joins the group first so the PGID can't be recycled while we scan for descendants (the reuse bug virgil-lsp hit), and
  kills the group if lspcheck itself is stopped before it has cleaned up, by any signal. It then leaves a process
  behind, outside the group, that removes the scenario's temporary workspace once the group has been killed; lspcheck
  names that directory over the sentinel's stdin, never as an argument. A workspace is still left behind if lspcheck is
  stopped before the server's sentinel has started, such as while a profile's workspace files are being copied, or after
  its own clean-up has ended the sentinel but before it has removed the workspace. Kill escalation:
  SIGTERM, grace, SIGKILL. The descendant search uses `/proc` on Linux, `ps` on macOS and the job's process
  list on Windows.
- `session`: tokio tasks for stdout (parsed there, so framing evidence is complete even if replies aren't consumed)
  and stderr (always drained); stdin writes bounded by a deadline. Generated request ids are random positive 31-bit
  integers, so a server can't prepare a reply before it sees the request (output already read when a request is sent
  can't answer it, but bytes still in the pipe can, so the randomness is what matters); ids match by **JSON value** (`1` and `1.0` are the
  same number). Scenarios can also choose explicit ids; R4 reserves its test ids before initialization so generated
  ids cannot collide with them. Each call has one absolute deadline covering its write and its reply; each scenario
  has its own timeouts and a bounded cleanup. After a write stops partway through a frame, lspcheck sends nothing more.
- `checks`: one module per area; each check declares id, basis, spec link, and a function over a `Session`.
- `capabilities`: K1's request table, positions and verdict, as pure functions.
- `metamodel`: the vendored LSP 3.17 meta-model, parsed once into typed structures, and K2's validation of JSON values
  against its types, as pure functions.
- `profile`: reads and validates a profile (`toml` with `serde`'s `deny_unknown_fields`), copies its files into each
  scenario's workspace, and merges its command and timeouts with the command line's.
- `report`, `cli` (clap).
Dependency versions, features and platform conditions are defined in [Cargo.toml](../Cargo.toml).
No network access at runtime.

## How we know it works
- `standin`: a test-only server binary (in the workspace) with fault flags, one per check:
  `--fault stdout-banner`, `char-length`, `string-id-to-number`, `reply-twice`, `reply-unsent-id`,
  `reply-to-notification`, `no-jsonrpc-field`, `result-and-error`, `wrong-unknown-error`, `exit-on-shutdown`,
  `exit-status`, `ignore-eof`, `orphan-child`, `bad-encoding`, … **Every check has a test that fails it on its fault and
  passes the clean stand-in.** That guards against false greens.
- Self-tests for the harness: partial frames, stderr floods, a server that stops reading stdin, a hung server, signals
  during spawn, cleanup after a crash.
- The [stock-server CI matrix](../ci/stock-servers/README.md) documents its baseline contract and update procedure.
  The [virgil-lsp profile](../examples/profiles/virgil-lsp.toml) exercises the packaged server and its analysis
  worker on a configured project.
- CI runs the tests on Linux, macOS and Windows, including the [L9 descendant checks](#lifecycle).
- The `integration` check compares the proposed merge with its base. It requires the stock-server matrix for
  changes to the source, profiles, dependencies, toolchain or matrix, and a dry run for changes to either release
  workflow. Each applicable run must succeed. If Git can't determine the changed paths, the check fails.

## Milestones
- **M0** repository, CI (fmt, clippy, test on Linux/macOS/Windows), transport + process + session, stand-in skeleton.
- **M1** framing and lifecycle checks (F*, L*), terminal + JSON report.
- **M2** correlation, cancellation, documents (J*, C*, D*), transcripts and `replay`.
- **M3** profiles, K1, JUnit/Markdown (released in v0.2.0); stock-server CI matrix (done); v0.1.0 release with prebuilt
  binaries (Linux x86_64/aarch64 static, macOS arm64/x86_64, Windows x86_64) and checksums. crates.io publishing needs the
  maintainer's token.
- **M4** dogfood in virgil-lsp: a pinned binary download in CI (a dependency + workflow change, so a human merge there).
  Done: virgil-lsp's `lspcheck-linux` job checks its freshly built server with the pinned v0.3.0 release.
- K2 meta-model validation (released in v0.3.0).
- Seeded source mutation (experimental, released in v0.5.0): see the
  [implementation plan](source-mutations.md#implementation-plan) for completed and remaining steps.

## Open questions
- MSRV policy: pin the toolchain in `rust-toolchain.toml` and support the last few stable releases.
