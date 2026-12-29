# A smaller baseline for review

**Proposal.** The released [CI example](../examples/ci/README.md) uses a reviewed server report.
The command and format below are proposed for a future release.

A maintainer deciding whether to accept a failing check needs to see the check, the outcome and
the conditions of the run. A full [JSON report](design.md#report) also contains the command, profile
path and diagnostics. Those can include private data. Keeping just the failures would lose the
evidence that a check used to pass.

## Proposed workflow

```sh
lspcheck baseline reference.json --output baseline.json
lspcheck compare --strict baseline.json current.json
```

The first command reads a completed reference report offline and writes a new file. It prints the
number of checks and the IDs of accepted failures so the reviewer can spot a narrow selection or
an unexpected failure. It exits 0 on success and 2 on invalid input or a write error. Publish the
file atomically and refuse an existing path, including a link to the input.

The second command accepts the compact format only on the left. Keep the current report in full
for private investigation. Comparing two ordinary reports continues to work. A pull request
must use the target branch's reviewed baseline and must never refresh it automatically.

## What goes into the file

Build a new document from a fixed list of fields. Removing selected keys from an existing report
could silently expose a new field when the report format grows. A separate schema also lets the
reader reject unexpected fields at every level.

| Field | Value |
| --- | --- |
| `schema` | `lspcheck-baseline-v1` |
| `lspcheck` | The producing tool's version, checked against the report |
| `host` | Recognised OS and architecture names |
| `inputs` | Validated [format 1 settings](regression-comparison.md#run-settings), including active mutation settings |
| `mutation` | The plan's format, seed and requested case count, or `null` |
| `results` | One row per reported check, including skips and checks without evidence, in catalogue order |

Each row keeps the catalogue ID, basis and verdict. A failure with structured causes also keeps
its sorted, distinct public codes. For example, a reviewed duplicate reply would look like this.

```json
{"id":"J2","basis":"MUST","verdict":"fail","causes":["duplicate-reply"]}
```

Exclude server arguments, profile paths, arbitrary settings, diagnostics, samples, file contents,
timestamps and transcripts. Do not hash private values. A digest can confirm a guess about a short
value. The baseline still reveals the checks, failures, platform, limits and any mutation seed.
Review it before sharing.

## When to refuse a baseline

- Require the producing binary's version, known host values, recognised settings and a valid mutation
  plan. Check every string in the settings against the same vocabulary the runner uses.
- Reject duplicate keys, repeated or unknown check IDs, incorrect bases and invalid cause codes.
  Require codes for failing checks that produce them. Use the catalogue for the version being run.
- Refuse any `ERROR`, a report with no `PASS` or `FAIL`, and a stopped or partial mutation run.
  A final case can start without finishing. Check the stop marker as well as the case count.
- Reject a compact baseline on the right, unknown baseline fields, a version or plan mismatch,
  or a current report missing the settings needed for comparison. Return 2 without printing
  untrusted values.

## How to compare

Reuse the ordinary [comparison rules](regression-comparison.md#verdict-rules), including lost
coverage when a previously judged check disappears. For a repeated failure with recorded causes,
a newly observed code counts as a new failure. A subset remains known. Only a pass establishes a
fix. Losing the record of causes makes the comparison incomplete.

Keep host and settings warnings. Omit the command and profile comparisons because the compact file
cannot establish either. The reviewer still needs to check the [workspace and profile](comparison-inputs.md).
A matching baseline cannot establish that the same server or fixture ran.

## Evidence and acceptance tests

A local prototype projected two runs each of Ruff 0.17.4 and texlab 5.26.0 on Linux x86-64 using
their [stock profiles](../examples/profiles/). Each pair produced identical baseline bytes.
The repeated texlab K2 failure for `textDocument/foldingRange` stayed known. Changing command,
profile and detail strings left the projected files unchanged.

Before shipping, repeat those checks with the CLI. Test an additional violation alongside an
accepted one, a narrower `--only` selection, interrupted mutation, unknown fields and pre-existing
output paths. Verify that private markers never reach the file, summaries or error messages.
