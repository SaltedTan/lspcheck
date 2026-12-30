# Portable baselines

A full [JSON report](design.md#report) can contain a server command, a profile path and diagnostics
from a private workspace. Use `lspcheck baseline` to save just the evidence needed to compare runs.
Keep the full report privately so you can investigate changes.

Portable baselines require lspcheck 0.10.0 or later. A baseline is tied to the version that created it.
When [upgrading CI](../examples/ci/README.md#upgrade-to-v0120), rerun the reference server and export
a fresh baseline before switching the workflow. A development build and the corresponding release
have different versions. For example, a baseline from `0.13.0-dev` will also need a new reference
run when you switch to `0.13.0`.

## Create and review a baseline

Run the reference server with `--json reference.json`. Review the failures and check that the run
covered the checks you want to enforce. Use the same lspcheck binary, profile and flags for the
candidate. These commands assume [lspcheck](../README.md#install) is on your `PATH`.

```sh
lspcheck baseline reference.json --output baseline.json
lspcheck --json current.json -- ./candidate-server --stdio
lspcheck compare --strict baseline.json current.json
```

The first command works offline. It publishes the file atomically at a new path and prints the check count
and IDs of accepted failures. For example, the [worked example](regression-comparison.md#worked-example)
produces `3 checks, accepted failures: L3`. A successful export exits 0, even with accepted failures.
Invalid input or a write error exits 2. Choose a fresh path in an existing directory. The command
refuses to overwrite an existing file, a hard link or a symbolic link.

Before sharing the file, review the check selection, failures, platform, limits and any mutation seed.
These stay visible. Keep the baseline on the target branch or in a protected artifact. Review updates
separately from the changes they accept. Automatically refreshing the baseline after a failure would
accept the regression.

## Confirm repeat runs

The development build can check whether a result repeats before you accept it. Run the same
reference server again with the same flags and a fresh `--json` path each time. For mutation runs,
set the same `--mutation-seed`. Pass one `--confirm` per additional full report.

```sh
lspcheck baseline reference.json --confirm second.json --confirm third.json --output baseline.json
```

Each report must qualify for export on its own. All runs must agree on the recorded server command,
profile path, OS, architecture, [run settings](regression-comparison.md#run-settings), mutation plan
and check selection. The verdicts, failure causes, K1 methods and K1 mutation failure flag must also
match. Row order, the order of cause and method lists, timings and detail text can vary.

The first mismatch exits 2 without writing a file. The message identifies the repeat by number.
Even a gain in coverage can reveal [an intermittent result](comparison-inputs.md#repeat-the-gopls-checks).
Investigate the difference before choosing a reference. If all runs agree, you get the same file
and summary as exporting the first report alone.

The command rejects a second path to the same file, including a hard link. A copy can still pass.
Only you can check that each file came from a fresh run and that the server binary, profile contents
and workspace stayed the same. The command and profile path stay out of the baseline.

## What goes into the file

| Field | Value |
| --- | --- |
| `schema` | `lspcheck-baseline-v1` |
| `lspcheck` | The version of the binary that produced the reference report |
| `host` | `os` (`linux`, `macos`, `windows`) and `arch` (`x86_64`, `aarch64`) |
| `inputs` | Validated [format 1 settings](regression-comparison.md#run-settings), including active mutation settings |
| `mutation` | The plan's `format`, `seed` and requested `cases`, or `null` |
| `results` | One row per reported check in catalogue order, including `skip` and `not-exercised` |

Each row keeps the catalogue ID, basis and verdict. A failure on a check that records
[cause codes](regression-comparison.md#failure-causes) also keeps a sorted list of distinct codes.
Version 0.12.0 records codes for J2, J4, J5, K1, K2, L5 and R1. The development build also
records D1, D3, D4, D5, D6, F1, L1, L3, L4, L6, L7, R2 and R4. Review the method names in
D1, D3 and D5 failures before sharing. A reviewed duplicate reply looks like this.

```json
{"id":"J2","basis":"MUST","verdict":"fail","causes":["duplicate-reply"]}
```

Since 0.11.0, K1 rows also retain the [methods K1 judged](regression-comparison.md#k1-method-coverage)
and any failing methods. Review these names before sharing a baseline. They can reveal which features
the server offers. The lists contain only names from K1's request table. A `mutation_failure` flag
marks a failure seen during mutation.

```json
{"id":"K1","basis":"MUST","verdict":"fail","causes":["textDocument/hover"],"methods":["textDocument/hover","workspace/symbol"]}
```

The exporter builds a new document from these fields. It omits server arguments, paths, arbitrary
client settings, diagnostics, samples, file contents, timestamps and transcripts. It leaves out
hashes of private values because a digest can confirm a guess about a short value.

## When a baseline is refused

- Resolve every `ERROR` and get at least one `PASS` or `FAIL`. For a mutation run, finish every
  requested case. A stop during the last case still counts as an interruption. M1 to M3 require
  a recorded plan unless they were skipped or the scenario failed to start.
- Use the same lspcheck binary to run, export and compare. A different version in the reference
  report at export or in the portable baseline at comparison makes the command exit 2.
  Rerun the reference server after an upgrade or if a failure lacks the required cause codes.
  This can also happen between development builds labelled `0.13.0-dev`. For example, an older
  baseline with a D1, D3 or D5 failure needs a fresh run if it predates method codes.
- Both inputs need recognised host values and settings, valid mutation plans, unique catalogue IDs
  with their correct bases, and valid cause codes where present. For example, K2 can record a
  `request:workspace/configuration` violation. Only the server sends that request, so a
  `result:workspace/configuration` violation would be invalid.
- Duplicate keys are invalid. Extra fields in a full report are omitted on export. Extra fields
  anywhere in a portable baseline make it invalid.

## Compare with a new run

Pass the portable file first and the full current report second. The usual
[verdict and exit rules](regression-comparison.md#verdict-rules) apply. A new cause of a known
failure counts as a new failure. A subset stays known. Only a pass establishes a fix. Missing
causes for a repeated failure or a narrower check selection mean lost coverage.

A changed host or run setting produces a warning. The mutation format, seed and case count must match.
The portable file cannot identify which server, profile or fixtures ran, so there are no command or
profile warnings. Check the [workspace and profile](comparison-inputs.md) separately.
