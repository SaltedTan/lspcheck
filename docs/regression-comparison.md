# Comparing two server runs in CI

Use `lspcheck compare [OPTIONS] BASELINE.json CURRENT.json` to catch new failures while allowing known
ones. The command reads a reviewed [JSON report](design.md#report) or [portable baseline](portable-baselines.md)
and a full current report. It leaves both files untouched and never starts a server, opens a workspace or
replays a transcript.

The baseline is a run you reviewed. The current report comes from the candidate build. Compare them by
check ID because a total count can hide a new failure when another check starts passing.

## Worked example

[Build both binaries](../CONTRIBUTING.md#run-your-first-check) from the current source. From the repository
root, choose two fresh report paths. The first command exits 0 because L3 is a policy check. The second
exits 1 because J2 is a MUST check.

```sh
target/debug/lspcheck --only J2,L3,L4 --json before.json -- target/debug/lspcheck-standin --fault reinitialize
target/debug/lspcheck --only J2,L3,L4 --json after.json -- target/debug/lspcheck-standin --fault reply-twice
```

Both reports have one failure. The comparison catches the new J2 failure and exits 1. The warning on
stderr reflects the different fault arguments.

```console
$ target/debug/lspcheck compare before.json after.json
warning: server command differs
REGRESSION   J2   MUST    PASS -> FAIL (duplicate-reply)
FIXED        L3   POLICY  FAIL -> PASS
1 regression, 1 fixed, 1 unchanged
```

The development build shows why J2 failed. Here the server answered one request twice.
If the reviewed baseline already had the J2 failure and nothing else changed, the comparison would count
it as a known failure and exit 0, even with `--strict`. For checks that record [failure causes](#failure-causes),
the comparison also looks for violations the baseline didn't record.

To share the reference without the command, profile path or diagnostics, export it first.

```console
$ target/debug/lspcheck baseline before.json --output baseline.json
3 checks, accepted failures: L3
$ target/debug/lspcheck compare baseline.json after.json
REGRESSION   J2   MUST    PASS -> FAIL (duplicate-reply)
FIXED        L3   POLICY  FAIL -> PASS
1 regression, 1 fixed, 1 unchanged
```

The comparison still exits 1. The command warning disappears because the portable file omits the command.

## Which reports can be compared?

Use the same lspcheck binary, profile, workspace, flags and timeouts for both runs. When upgrading lspcheck,
rerun the reference server with the new binary first. Development builds can share a version string.

Both inputs must be regular files containing one JSON object each. Only the first input may be a
[portable baseline](portable-baselines.md) (`lspcheck-baseline-v1`). In that case, both inputs need the
running binary's version, catalogue IDs and bases, a recognised host and format 1 settings. The comparison
still warns about host and setting changes. It cannot compare server commands or profile paths.

For two full reports, the following rules also allow comparisons from older lspcheck versions.

- Both reports must use `lspcheck-report-v1`, the same nonempty `lspcheck` version string and a nonempty
  `results` array.
- Each result needs a unique `id` matching `^[A-Z]+[1-9][0-9]*$`, a `basis` of `MUST`, `SHOULD` or `POLICY`,
  and a `verdict` of `pass`, `fail`, `skip`, `not-exercised` or `error`. Shared IDs must have the same basis.
  The command accepts IDs outside its own catalogue. It rejects duplicate fields used for comparison and
  ignores unrelated fields.
- A change in `server`, `profile` or `host` produces a warning on stderr. A new binary path is common.
  The warning names the field without printing arguments, paths, server messages or free-form details.
  A matching profile path cannot establish that the file contents stayed the same. For example, changing
  which process may outlive the server can turn L9 from `FAIL` to `PASS` with no change to the server.
  For a release comparison, run both binaries against the same checkout of the profile and its fixtures.

### Run settings

A changed setting can explain a changed verdict. For example, if you see
`warning: inputs.request_timeout_ms differs`, check the request timeout in both runs. Setting a timeout
to `5s` in a profile and passing `--timeout 5` have the same effect and produce no warning.
Warnings appear on stderr and in the comparison files. They never change the exit status, even with `--strict`.

The optional `inputs` object in a server report has its own `format` number. Format 1 records the
following settings after applying defaults, profile values and command-line overrides.

| Field | Meaning |
| --- | --- |
| `startup_timeout_ms`, `request_timeout_ms`, `exit_timeout_ms` | Time limits in milliseconds |
| `max_frame_bytes`, `max_output_bytes`, `large_document_mib` | Inspection limits and R3's document size |
| `descendant_allowlist` | Whether the profile allows any named processes to outlive the server |
| `mutation` | The settings below for a recorded mutation run, otherwise `null` |

`inputs.mutation` includes `steps`, ordered `operators`, `max_document_bytes`, eligible `requests` in K1
order, `requests_per_step`, `run_timeout_ms`, recovery `probes`, `settle_timeout_ms`, `recovery_timeout_ms`,
`expect` and `no_errors`. Request probes retain their order. When selected, `publishDiagnostics` is
recorded last because the runner observes those notifications independently. The server's advertised
capabilities determine which requests can actually run.

Two full reports can omit settings. An absent or null `inputs` on one side only, or an unsupported
format on either side, produces one warning that settings couldn't be compared. A malformed format or
invalid format 1 record exits 2. The existing version and mutation plan requirements still apply.

The record omits process names, paths, file contents, free-form client settings and mutation fragments.
If L9 changes and both runs used an allowlist, check `[allow].descendants` in both profiles. The
[allowlist example](comparison-inputs.md#three-ways-a-verdict-can-change) shows why this matters even
when both lists have the same length.

### Mutation runs

Mutation can affect [checks outside M1–M3](source-mutations.md#verdict-rules), so `compare` checks the
mutation plan even with a filter such as `--only F1`. Without a mutation run, a full report may omit
`mutation` or set it to null. A portable baseline always includes the field and uses null in this case.
Otherwise both inputs need the same `format`, `seed` and requested `cases`. A full report must record
integer counts with `cases > 0` and `0 <= cases_run <= cases` and a string or null for `stopped`.
A portable baseline records only the plan because export requires a completed run.

The comparison is incomplete if either run started fewer cases than requested or had a non-null `stopped`
value. The stop message stays private. The runner increments `cases_run` at the start of a case.
For example, with the [mutation fixture](../tests/fixtures/standin-mutation.toml),
`--only F1 --mutate --mutation-cases 1` and the stand-in's `exit-on-unbalanced` fault, F1 passes and
`cases_run` is 1 even though the server exited during the first edit. Only `stopped` reveals the interruption.

Pin the seed explicitly and keep the seed files, operator settings and lexicon fixed. The comparison
cannot verify the seed text or lexicon. It ignores isolated reruns and message samples.

## Failure causes

Two `FAIL` verdicts can hide a change. Suppose the baseline server answered a request twice.
The new server sends a reply for an ID the client never used. Both fail J2, but the second run
shows a different violation. With reports from v0.10.0 or later, the comparison exits 1.

```console
NEW FAILURE  J2   MUST    FAIL -> FAIL (new: unsent-id)
1 new failure
```

A failing result can carry a `causes` array of distinct codes. The order and frequency of violations
don't matter. The codes describe what lspcheck observed, so a newly observed cause doesn't date
the bug or establish that the previous one was fixed.

| Check | What a code identifies |
| --- | --- |
| D1, D3, D5 (development build) | The LSP method that supplied a failing position, such as `textDocument/publishDiagnostics`. D1 covers both documents and mutation. D3 records only methods that show a change was applied incorrectly. D5 records only those that show incorrect line splitting. |
| D4 (development build) | The prefix identifies the request about a closed file (`closed`), a file on disk that was never opened (`disk`), a nonexistent file (`missing`), or the final plain request (`plain`). The suffix is `unanswered` or `server-lost`. |
| D6 (development build) | A `selectionRange` reply has the wrong number of entries (`entry-count`), a range excludes the requested position (`position-outside`), or a parent range excludes part of its child (`parent-containment`). Both the documents and mutation scenarios contribute codes. |
| F1 (development build) | Bytes outside a frame (`stray-bytes`), an invalid or unfinished header (`bad-header`), invalid JSON in the body (`invalid-json`) or a body that ended early (`truncated-body`). F1 records all kinds observed across the run, even when the detail shows only the first in each scenario. |
| J2 | A duplicate reply (`duplicate-reply`), a reply before the request (`early-reply`) or a reply to an ID never sent (`unsent-id`). |
| J4 (since v0.12.0) | Which unknown request failed (`plain` or `dollar` for `$/`) and how (`wrong-response` or `unanswered`). For example, `dollar:wrong-response` means the `$/` request got something other than a well-formed `MethodNotFound` error. |
| J5 | An envelope rule. For example, an error with a noninteger code and a missing message contributes both `error-code` and `error-message`. |
| K1 (since v0.11.0) | An advertised method that returned an unexcused `MethodNotFound` (`-32601`), such as `textDocument/hover`. Repeated positions and mutation cases share one code per method. |
| K2 | The role and LSP method, such as `result:textDocument/hover` or `notification:window/logMessage`. Two invalid fields in hover results share a code. |
| L1 (development build) | Before `initialize`, a request got a reply other than a well-formed `ServerNotInitialized` error (`wrong-response`) or went `unanswered`. A reply to the notification (`notification-reply`) can occur alone or alongside either request failure. |
| L3 (development build) | The second `initialize` got a result or a malformed error (`initialize:wrong-response`), went unanswered (`initialize:unanswered`), or got a valid error but the next plain request went unanswered (`probe:unanswered`). |
| L4 (development build) | The server gave a wrong `shutdown` reply (`wrong-response`), left it `unanswered`, or gave a valid reply and exited before the client sent `exit` (`premature-exit`). |
| L5 (since v0.12.0) | The request after shutdown got a reply other than a well-formed `InvalidRequest` error (`wrong-response`) or went `unanswered`. |
| L6, L7 (development build) | After `exit`, the server exited with an unexpected status (`wrong-status`) or stayed alive past the deadline (`still-running`). L6 expects status 0 after shutdown. L7 expects status 1 without shutdown. |
| R1 (since v0.12.0) | The server replied incorrectly to a malformed JSON body (`wrong-response`), exited without answering the next request (`server-exit`), or left that request `unanswered` with no exit observed. |
| R2 (development build) | The server returned a result for wrongly typed parameters (`params:unexpected-result`), sent a malformed reply (`params:malformed-response`), exited (`params:server-exit`) or left the request unanswered (`params:unanswered`). After a valid error, an exit or missing reply on the follow-up request gives `probe:server-exit` or `probe:unanswered`. |
| R4 (development build) | Which [request ID](design.md#capabilities-and-robustness) lacked an exact match in a reply. The eight probes are `zero`, `minus-one`, `max-integer`, `min-integer`, `empty-string`, `long-string`, `non-ascii-string` and `numeric-string`. |

Suppose D3 failed on diagnostics in the reference run. In the next run, document symbols also
carry positions that fit only the old text. The comparison exits 1 and shows the additional method.

```console
NEW FAILURE  D3   MUST    FAIL -> FAIL (new: textDocument/documentSymbol)
```

Multiple bad positions from one method count once per check. A new position from the same method
can change the detail without changing the comparison. Keep the full reports to investigate it.

If a request about a closed file times out while the server keeps running with
its output open, D4 records `closed:unanswered`. If lspcheck sees the process exit or its output
close after `didClose`, D4 records `closed:server-lost` whether the write succeeded or failed.
A closed pipe alone cannot establish a process exit.
[Compare real server versions](comparison-inputs.md#method-coverage-and-document-requests) to
see an example of a D4 regression.

Suppose a server used to return a result for a request with invalid parameters. It now exits
before answering. Both runs fail R2. With reports from the development build, `compare --strict`
reports the new cause and exits 1.

```console
NEW FAILURE  R2   POLICY  FAIL -> FAIL (new: params:server-exit)
1 new failure
```

If the server sends a valid error and then exits before answering the follow-up request, the
code is `probe:server-exit`.

R1 can record both a wrong response and a loss of service. Ignoring the malformed body and answering
the next request is allowed. A missing reply counts only if lspcheck delivered the request
and could inspect the whole wait. R1 and R2 can also establish a server exit before the follow-up
request could be written.

For R4, `numeric-string` means the request with ID `"7"` got no matching reply. The code alone
cannot tell you whether the server converted the ID to a number or ignored the request. R4 omits
requests it couldn't deliver and waits during which it might have missed the reply.

A new cause on a `MUST` check such as [F1](comparison-inputs.md#why-gopls-results-vary) fails CI
by default. A new cause on a `SHOULD` or `POLICY` check appears in the summary by default and
affects the exit status with `--strict`.

When both verdicts are `FAIL`, any cause absent from the baseline counts as one **new failure** for
that check. If every current cause was already present, the failure is **known**, even if some
previous causes weren't observed again. Only a `PASS` can establish a fix. Keep the original reports
to investigate changes within a code or in checks without codes.

Two reports without causes compare by verdict, as in v0.9.0. If only the current failure has codes,
the comparison warns once (`causes`) and keeps the verdict-only result. If only the baseline failure
has codes, the comparison reports **lost** coverage. The reader rejects empty lists, duplicates,
unrecognised codes, conflicting outcomes for the same request and codes on results other than `FAIL`.
The same-version rule still applies.

## K1 method coverage

With reports from v0.11.0 or later, `compare` shows which methods K1 gained or lost. Suppose a server
already fails K1 for `textDocument/documentColor`. If it starts returning `MethodNotFound` for completion
too, the comparison exits 1 with either a full report or a portable baseline.

```console
NEW FAILURE  K1   MUST    FAIL -> FAIL (new: textDocument/completion)
1 new failure
```

A server can also stop advertising completion. If both builds pass K1 on the remaining methods,
the comparison exits 0 even with `--strict`.

```console
CHANGED      K1   MUST    PASS -> PASS (lost coverage: textDocument/completion)
1 changed
```

To block this change in CI, use `--require-k1-coverage` (development build). Both runs must
record at least one method, and K1 must judge every baseline method again. Gaining another
method cannot make up for losing completion. A full report or a portable baseline works.

```console
$ lspcheck compare --require-k1-coverage baseline.json current.json
INCOMPLETE  current run did not recheck every K1 method in the baseline
CHANGED      K1   MUST    PASS -> PASS (lost coverage: textDocument/completion)
1 changed
```

This example exits 2. The requirement also catches a missing K1 row, a skipped K1 check or an
older report without method evidence. Use it alongside `--strict` to check both coverage and
new failures of any basis. A new `MUST` failure still takes priority and exits 1.

The `methods` array on K1 lists each method once, in sorted order. A method counts when the
capabilities scenario judged at least one answer, including an error. Unsent and unanswered requests
and replies excused because the server may have withdrawn a capability don't count. Check the original
reports for the reason coverage changed. If K1 stops judging **all** methods and goes from `PASS` or
`FAIL` to `N/E`, the comparison still reports **lost** coverage for the check and exits 2 in isolation.

K1 records an empty array for `N/E` and omits the field on `SKIP` and `ERROR`. When comparing two
`PASS`, `FAIL` or `N/E` results, a missing array on just one side produces a warning (`k1-methods`).
The comparison lists gains and losses only when both sides recorded coverage. A known failure with
changed coverage still appears in the terminal and Markdown summary.

A `FAIL` to `PASS` transition counts as **fixed** only when the baseline identifies the failing methods
and K1 judged all of them again. Otherwise it counts as **changed**. The same caution applies when
the baseline records `mutation_failure: true`. Mutation adds failing methods to `causes`, but its sample
of requests varies with the edits and does not contribute to `methods`. A passing run on the original
document cannot verify a fix for the mutated document. Check the mutation cases separately.

## Verdict rules

Read across from the baseline to the current result. `N/E` means `not-exercised`. An absent ID has no row,
as can happen with `--only`. A profile skip produces an explicit `SKIP` row.

| Baseline ↓ / Current → | PASS | FAIL | SKIP | N/E | ERROR | Absent |
| --- | --- | --- | --- | --- | --- | --- |
| PASS | Same | Regression | Lost | Lost | Error | Removed |
| FAIL | Fixed | [See causes](#failure-causes) | Lost | Lost | Error | Removed |
| SKIP | Gained | New failure | Same | Changed | Error | Removed |
| N/E | Gained | New failure | Changed | Same | Error | Removed |
| ERROR | Gained | New failure | Changed | Changed | Error | Removed |
| Absent | Added | New failure | Added | Added | Error | — |

- **Regression** requires a previous pass. A **new failure** without a previous judgement has the same
  effect on CI, but can't establish when the rule was first broken. A failure or error on a newly added
  ID carries an `(added)` marker. Each row counts once.
- **Fixed** requires a previous failure and a current pass. For K1, [method coverage](#k1-method-coverage)
  can make a pass after a failure or another pass count as **changed** instead.
- **Lost** means the check stopped producing a verdict or stopped recording causes for a repeated
  failure. **Removed** means the current report omitted a baseline check entirely.
  Both require attention, including when someone narrowed `--only`.
- **Gained** means an unjudged check now passes. **Changed** means the evidence changed without
  establishing a fix or a new failure. Every current **Error** remains inconclusive, even a repeated one.

The command prints changed rows and current errors in current report order, then removed IDs in baseline
order. It counts unchanged checks and known failures separately. Row order, timings, descriptions and
scenario names have no effect on the decision.

### Exit status

Invalid or incompatible input exits 2 with a diagnostic and no verdict summary. For comparable reports,
the command shows all findings, identifies any incomplete run and uses the first matching rule below.

1. Exit **1** for a regression or new failure of a `MUST` check.
2. Exit **2** for any current error, lost or removed check, incomplete mutation run, unmet
   [K1 coverage requirement](#k1-method-coverage), or a report on either side with no `PASS` or `FAIL` at all.
3. With `--strict`, exit **1** for a regression or new failure of a `SHOULD` or `POLICY` check.
4. Otherwise exit **0**. New `SHOULD` and `POLICY` failures still appear in the output.

## Saving a comparison

```sh
lspcheck compare before.json after.json --json comparison.json --markdown summary.md
```

Use either flag or both. Choose a new path for each file in an existing directory. The command still
prints the terminal summary and writes the requested files even when the comparison exits 1 or 2.
Invalid or incompatible inputs produce no comparison files. A write failure exits 2 and can leave
an earlier output in place. Existing files are never overwritten.

Markdown shows the comparison status, counts, warnings and incomplete runs. Its table lists changes
and errors in terminal order. If there are none, the table is omitted. Neither format copies server
arguments, paths, free-form details or mutation stop messages from the reports.

### JSON format

The `schema` is `lspcheck-comparison-v1`. Keep the original reports for future comparisons.
The [worked example](#worked-example) produces this document.

```json
{
  "schema": "lspcheck-comparison-v1",
  "strict": false,
  "status": 1,
  "incomplete": false,
  "warnings": ["server"],
  "incomplete_runs": [],
  "counts": {"regression": 1, "fixed": 1, "unchanged": 1},
  "results": [
    {"id": "J2", "basis": "MUST", "before": "pass", "after": "fail", "change": "regression", "new_causes": ["duplicate-reply"]},
    {"id": "L3", "basis": "POLICY", "before": "fail", "after": "pass", "change": "fixed"},
    {"id": "L4", "basis": "MUST", "before": "pass", "after": "pass", "change": "unchanged"}
  ]
}
```

- `strict` records whether you passed `--strict`. `status` is the [comparison's exit status](#exit-status).
  An incomplete comparison can still have status 1 when a new `MUST` failure takes precedence.
- `incomplete` is true for current errors, lost or removed checks or any entry in `incomplete_runs`.
  Each entry gives a `side` (`baseline` or `current`) and a `reason`, such as `no-verdicts` or `mutation-stopped`.
- With `--require-k1-coverage`, the comparison includes `"require_k1_coverage": true`. A missing or empty
  method list gives `no-k1-methods` on the affected side. A nonempty current list missing a baseline
  method gives `lost-k1-methods`. The check's `change` and the method lists still describe what happened.
- `warnings` lists changed fields by name, such as `server`, `profile`, `host` or `inputs.mutation.steps`.
  The code `inputs` means the settings couldn't be compared. The code `causes` means a repeated
  failure has causes only in the current report. The code `l9-allowlist` means L9 changed
  while both runs used an allowlist. It makes no claim about whether the allowed names changed.
  The code `k1-methods` means only one result recorded K1 method coverage.
- `results` includes every ID in current order, then removed IDs in baseline order. An absent verdict
  is JSON `null`. Each `change` follows the [verdict rules](#verdict-rules) and is one of `regression`,
  `new-failure`, `fixed`, `known-failure`, `error`, `lost`, `removed`, `gained`, `added`, `changed` or `unchanged`.
  For a `regression` or `new-failure`, `new_causes` lists the recorded codes in sorted order. If the
  baseline already failed, it lists only the additional codes. If the baseline never judged the
  check, the codes describe the current failure without establishing when it began.
  K1 can include sorted `gained_methods` and `lost_methods` lists. Empty lists are omitted.
  `counts` uses the same names and omits zeros.

## Using it in CI

The [GitHub Actions example](../examples/ci/README.md) builds a server from a pull request and reads
the reviewed baseline from its base commit. When upgrading, [merge the new baseline first](../examples/ci/README.md#upgrade-to-v0120)
so the workflow can read it from the target branch.

Use a fresh output path. A usage error can leave a previous report untouched. A run that exits 1 can still
produce a valid report with known failures. Preserve other failures, including a report the runner couldn't
write. This script assumes a reviewed `baseline.json` and a build with `compare` on your `PATH`.

```sh
set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
status=0
lspcheck --json "$dir/current.json" -- ./server --stdio >"$dir/run.log" 2>&1 || status=$?
case "$status" in
  0|1) ;;
  *) echo "lspcheck could not complete the run (exit $status)" >&2; exit "$status" ;;
esac

status=0
lspcheck compare --strict baseline.json "$dir/current.json" --markdown "$dir/summary.md" || status=$?
if [ -n "${GITHUB_STEP_SUMMARY:-}" ] && [ -f "$dir/summary.md" ]; then
  if ! cat "$dir/summary.md" >> "$GITHUB_STEP_SUMMARY"; then
    [ "$status" -ne 0 ] || status=2
  fi
fi
exit "$status"
```

GitHub Actions creates the step summary file in advance. Append the saved Markdown to it so earlier
entries survive. If the append fails, the script keeps a failing comparison's exit status and
returns 2 for an otherwise successful comparison. It deletes the temporary log, report and summary on exit.
Keep reports private unless reviewed for [sensitive data](../SECURITY.md#sharing-evidence-safely).
Use a trusted baseline from the target branch or a protected CI artifact. Review updates separately.
Refreshing it automatically after a failure would accept the regression.

## How this differs from the stock-server matrix

[The stock-server comparator](../ci/stock-servers/compare) guards changes to lspcheck itself. It flags
improvements and catalogue changes for review and permits documented alternatives such as `pass|fail`.
A single server report cannot express those alternatives.
