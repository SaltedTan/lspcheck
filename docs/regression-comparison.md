# Comparing two server runs in CI

Use `lspcheck compare [--strict] BASELINE.json CURRENT.json` to catch new failures while allowing known
ones. The command reads two [JSON reports](design.md#report) locally. It leaves both files untouched and
never starts a server, opens a workspace or replays a transcript.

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
REGRESSION   J2   MUST    PASS -> FAIL
FIXED        L3   POLICY  FAIL -> PASS
1 regression, 1 fixed, 1 unchanged
```

If the reviewed baseline already had the J2 failure and nothing else changed, the comparison would count
it as a known failure and exit 0, even with `--strict`. Two failures of one check may have different causes.
Inspect the original reports to investigate.

## Which reports can be compared?

Use the same lspcheck binary, profile, workspace, flags and timeouts for both runs. When upgrading lspcheck,
rerun the reference server with the new binary first. Development builds can share a version string.

- Both inputs must be regular files containing one JSON object each. The schema must be `lspcheck-report-v1`.
  Both reports must have the same nonempty `lspcheck` version string and a nonempty `results` array.
- Each result needs a unique `id` matching `^[A-Z]+[1-9][0-9]*$`, a `basis` of `MUST`, `SHOULD` or `POLICY`,
  and a `verdict` of `pass`, `fail`, `skip`, `not-exercised` or `error`. Shared IDs must have the same basis.
  The command accepts IDs outside its own catalogue. It rejects duplicate fields used for comparison and
  ignores unrelated fields.
- A change in `server`, `profile` or `host` produces a warning on stderr. A new binary path is common.
  The warning names the field without printing arguments, paths, server messages or free-form details.
  A matching profile path cannot establish that the file contents stayed the same.

### Mutation runs

Mutation can affect [checks outside M1–M3](source-mutations.md#verdict-rules), so `compare` checks the
mutation plan even with a filter such as `--only F1`. Both reports may omit `mutation` or set it to null.
Otherwise both need the same `format`, `seed` and requested `cases`. Counts must be integers with
`cases > 0` and `0 <= cases_run <= cases`. The `stopped` field must contain a string or null.

The comparison is incomplete if either run started fewer cases than requested or had a non-null `stopped`
value. The stop message stays private. The runner increments `cases_run` at the start of a case.
For example, with the [mutation fixture](../tests/fixtures/standin-mutation.toml),
`--only F1 --mutate --mutation-cases 1` and the stand-in's `exit-on-unbalanced` fault, F1 passes and
`cases_run` is 1 even though the server exited during the first edit. Only `stopped` reveals the interruption.

Pin the seed explicitly and keep the seed files and operator settings fixed. The reports omit those files'
contents and settings. The comparison ignores isolated reruns and message samples.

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
  effect on CI, but can't establish when the rule was first broken. A failure or error on a newly added
  ID carries an `(added)` marker. Each row counts once.
- **Fixed** requires a previous failure and a current pass. **Lost** means the check no longer gave a verdict
  on a rule it previously judged. **Removed** means the current report omitted a baseline check entirely.
  Both require attention, including when someone narrowed `--only`.
- **Gained** means an unjudged check now passes. **Changed** means the evidence changed without a pass
  or failure. Neither counts as a fix. Every current **Error** remains inconclusive, even a repeated one.

The command prints changed rows and current errors in current report order, then removed IDs in baseline
order. It counts unchanged checks and known failures separately. Row order, timings, descriptions and
scenario names have no effect on the decision.

### Exit status

Invalid or incompatible input exits 2 with a diagnostic and no verdict summary. For comparable reports,
the command shows all findings, identifies any incomplete run and uses the first matching rule below.

1. Exit **1** for a regression or new failure of a `MUST` check.
2. Exit **2** for any current error, lost or removed check, incomplete mutation run, or a report on either
   side with no `PASS` or `FAIL` at all.
3. With `--strict`, exit **1** for a regression or new failure of a `SHOULD` or `POLICY` check.
4. Otherwise exit **0**. New `SHOULD` and `POLICY` failures still appear in the output.

## Using it in CI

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
  0|1) lspcheck compare --strict baseline.json "$dir/current.json" ;;
  *) echo "lspcheck could not complete the run (exit $status)" >&2; exit "$status" ;;
esac
```

The example redirects the server run's output to a temporary log and deletes it with the report on exit.
Keep reports private unless reviewed for [sensitive data](../SECURITY.md#sharing-evidence-safely).
Use a trusted baseline from the target branch or a protected CI artifact. Review updates separately.
Refreshing it automatically after a failure would accept the regression.

## How this differs from the stock-server matrix

[The stock-server comparator](../ci/stock-servers/compare) guards changes to lspcheck itself. It flags
improvements and catalogue changes for review and permits documented alternatives such as `pass|fail`.
A single server report cannot express those alternatives.
