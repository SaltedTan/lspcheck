# Comparing two server runs in CI

**Draft for discussion, 2026-12-29.** The proposed `compare` command is separate from the v0.8.0 release.

## What changed since the last good build?

A server can have a known failure and still need protection against new ones. Eleven of the twelve pinned
servers in the [stock matrix](../ci/stock-servers/README.md) have at least one expected failure in their
default run. A total count can hide a new failure when another check starts passing.

Compare two saved [JSON reports](design.md#report) by check ID. Read both files locally, without starting a
server, opening a workspace or replaying a transcript. The baseline is an earlier run the maintainer reviewed.
The current report comes from the candidate build.

### Worked example

These commands produce the inputs with the [stand-in server](../CONTRIBUTING.md#run-your-first-check).
The first exits 0 because L3 is a policy check. The second exits 1 because J2 is a MUST check.

```sh
target/debug/lspcheck --only J2,L3,L4 --json before.json -- target/debug/lspcheck-standin --fault reinitialize
target/debug/lspcheck --only J2,L3,L4 --json after.json -- target/debug/lspcheck-standin --fault reply-twice
```

Both reports have one failure. The proposed output shows why CI should stop.

```console
$ lspcheck compare before.json after.json
warning: server command differs
REGRESSION  J2  MUST    PASS -> FAIL
FIXED       L3  POLICY  FAIL -> PASS
1 regression, 1 fixed, 1 unchanged
```

This comparison exits 1. If J2 already failed in the reviewed baseline and nothing else changed, the
comparison would count J2 as a known failure and exit 0. Two failures of one check may have different
causes, so a stable verdict can hide a second bug. Inspect the original reports to investigate.

## Which reports can be compared?

Proposed syntax is `lspcheck compare [--strict] BASELINE.json CURRENT.json`. Neither file is modified.

- Read one JSON object per file with `schema` equal to `lspcheck-report-v1`, a nonempty `lspcheck` version
  string and a nonempty `results` array. Each result needs a unique `id`, a `basis` of `MUST`, `SHOULD` or
  `POLICY`, and a `verdict` of `pass`, `fail`, `skip`, `not-exercised` or `error`. Accept IDs matching
  `^[A-Z]+[1-9][0-9]*$` even if the installed binary doesn't know them. Reject malformed input, trailing
  data, duplicate fields used by the comparison, repeated IDs and unknown verdicts or bases. Ignore unrelated fields.
- Require the same recorded lspcheck version on both sides and the same basis for each shared ID. A change
  to the check itself can change a verdict. When upgrading lspcheck, rerun the reference server with the new
  binary first. Development builds can share a version string, so pin the same binary in CI.
- Warn if `server`, `profile` or `host` differs. A new binary path is common. Report only which field changed.
  Never print arguments, paths from the reports, server messages or free-form details. A profile path cannot
  establish that the file, workspace or timeouts stayed the same. Keep these inputs fixed in CI.

### Mutation runs

Mutation can affect [checks outside M1–M3](source-mutations.md#verdict-rules). Check the `mutation` field
even when the user selected only other checks. Both reports may omit it or set it to null. Otherwise require
two summaries with the same `format` (u32), `seed` (u64) and requested `cases`. Require integer counts with
`cases > 0` and `0 <= cases_run <= cases`, and a `stopped` field containing a string or null.

Mark the comparison incomplete if either run started fewer cases than requested or if either `stopped`
value is non-null. Never print the stop message. The runner increments `cases_run` at the start of a case.
For example, with the [mutation fixture](../tests/fixtures/standin-mutation.toml),
`--only F1 --mutate --mutation-cases 1` and the stand-in's `exit-on-unbalanced` fault, F1 passes and
`cases_run` is 1 even though the server exited during the first edit. Only `stopped` reveals the interruption.

Pin the seed explicitly and keep the seed files and operator settings fixed. The report omits the files'
contents and operator settings. Ignore isolated reruns and message samples.

## Verdict rules

Read across from the baseline to the current result. `N/E` means `not-exercised`. An absent ID has no row,
as can happen with `--only`. A profile skip produces an explicit `SKIP` row.

| Baseline ↓ / Current → | PASS | FAIL | SKIP | N/E | ERROR | Absent |
| --- | --- | --- | --- | --- | --- | --- |
| PASS | Same | Regression | Lost | Lost | Error | Removed |
| FAIL | Fixed | Known | Lost | Lost | Error | Removed |
| SKIP | Gained | New failure | Same | Changed | Error | Removed |
| N/E | Gained | New failure | Changed | Same | Error | Removed |
| ERROR | Gained | New failure | Changed | Changed | Error | Removed |
| Absent | Added | New failure | Added | Added | Error | — |

- **Regression** requires a previous pass. A **new failure** without a previous judgement has the same
  effect on CI, but can't establish when the rule was first broken. Mark every current-only ID as added,
  including new failures and errors. Count each row once.
- **Fixed** requires a previous failure and a current pass. **Lost** means the check no longer gave a verdict
  on a rule it previously judged. **Removed** means the current report omitted a baseline check entirely.
  Both require attention, including when someone narrowed `--only`.
- **Gained** means an unjudged check now passes. **Changed** means the evidence changed without a pass
  or failure. Neither counts as a fix. Every current **Error** remains inconclusive, even a repeated one.
- Print changed rows and current errors in current report order, then removed IDs in baseline order. Count
  unchanged checks and known failures separately. Ignore row order, timings, descriptions and scenario names
  when deciding whether a result changed.

### Exit status

Invalid or incompatible input exits 2 with a diagnostic and no verdict summary. For comparable reports,
show all findings, identify which run was incomplete and why, and use the first matching rule below.
This follows the [run command's precedence](../src/report.rs) while allowing reviewed failures to remain.

1. Exit **1** for a regression or new failure of a `MUST` check.
2. Exit **2** for any current error, lost or removed check, incomplete mutation run, or a report on either
   side with no `PASS` or `FAIL` at all.
3. With `--strict`, exit **1** for a regression or new failure of a `SHOULD` or `POLICY` check.
4. Otherwise exit **0**. Always show new `SHOULD` and `POLICY` failures, even when they don't affect the status.

## Using it in CI

Use a fresh output path. A usage error can leave a previous report untouched. A run that exits 1 can still
produce a valid report with known failures. Preserve other failures, including a report the runner couldn't
write. This example assumes a reviewed baseline and the proposed command.

```sh
set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
status=0
lspcheck --json "$dir/current.json" -- ./server --stdio >"$dir/run.log" 2>&1 || status=$?
case "$status" in
  0|1) lspcheck compare --strict baseline.json "$dir/current.json" ;;
  *) echo "lspcheck could not complete the run (exit $status)" >&2; exit "$status" ;;
esac
```

The example redirects the server run's output to a temporary log and deletes it with the report on exit.
Keep reports private unless reviewed for [sensitive data](../SECURITY.md#sharing-evidence-safely).
Use a trusted baseline from the target branch or a protected CI artifact. Review updates separately.
Refreshing it automatically after a failure would accept the regression.

## Implementation and tests

1. Add a typed reader and a pure comparison function in `src/compare.rs`. Validate both inputs before
   printing results. Match IDs by exact value. Use the recorded basis even for unfamiliar IDs.
2. Add `Cmd::Compare` in [the CLI](../src/main.rs) before any process or runtime setup. Start with terminal
   output. Keep the existing report schema, run command and exit statuses unchanged.
3. Test every cell above across all three bases and both strictness settings. Include mixed outcomes, reordered
   rows, a narrower selection, duplicate fields and IDs, truncated JSON, incompatible versions and private
   strings that must never appear in output. Test an early stop and the last-case interruption above on
   both sides. Exercise the worked example end to end and check the exit status when the same failure persists.

Keep [the stock-server comparator](../ci/stock-servers/compare) separate. It guards changes to lspcheck
itself, flags improvements and catalogue changes for review, and permits documented alternatives such as
`pass|fail`. A single server report cannot express those alternatives.
