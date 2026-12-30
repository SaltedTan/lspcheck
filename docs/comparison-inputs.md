# How much can a baseline tell us?

The [comparison command](regression-comparison.md) matches verdicts by
check ID. A change tells us what lspcheck observed. To attribute it to a server release we also need to
know what else changed between runs.

## Three ways a verdict can change

- **Server behaviour.** With the [Ruff profile](../examples/profiles/ruff.toml), 0.14.0 left D4's request
  about a closed document unanswered for 30 seconds in both runs. Version 0.17.4 answered with `null`
  in all three runs. Comparing forwards reports a fix. Comparing backwards reports a regression and
  exits 1 only with `--strict`, since D4 is a policy check.
- **Available evidence.** We ran gopls 0.24.0 and 0.25.0 twice each with mutation enabled. Each release
  published diagnostics for document version 10 in one run. D1 passed in those runs. The other two runs
  had no informative positions for D1. This matches the [known variation](../ci/stock-servers/gopls.mutation.verdicts).
  A pass followed by no evidence loses coverage and exits 2, even on the same binary.
- **Profile policy.** On Linux, run the stand-in with `--fault orphan-child` and check L9. In the same
  profile file, change `[allow].descendants` from `["some-other-daemon"]` to `["lspcheck-standi"]`
  (the default stand-in's Linux process name). L9 changes from `FAIL` to `PASS`. The comparison still
  says `FIXED` and now warns you to check the allowlists. Both the profile path and the number of allowed
  names stayed the same.

### Repeating the release checks

We collected reports with lspcheck at `b7a1ae2` on Linux x86-64 and compared them with the build
that adds JSON and Markdown output. To repeat the runs, select each server binary through `PATH`
so the command stays the same. Set `server` to the [profile name](../examples/profiles/) and `out`
to a fresh directory for each run. Keep reports from runs that exit 1.

```sh
lspcheck --profile "examples/profiles/$server.toml" --json "$out/report.json" --transcripts "$out/transcripts"
```

For Ruff 0.17.4 and 0.17.5, gopls 0.24.0 and 0.25.0 with Go 1.27.3, and clangd 22.1.6 and 23.1.0,
run three times as above and twice with `--mutate --mutation-seed 20261115 --mutation-cases 10`.
For Ruff 0.12.0 and 0.14.0, gopls 0.20.0 and clangd 20.1.8, run twice without mutation.
Compare each distinct pair for the same server and mode in both directions, with and without `--strict`.

Those 38 reports gave 476 comparisons. The only changes were D4 on Ruff and D1 on gopls. The terminal,
JSON and Markdown agreed with the recorded verdicts. The comparisons share reports, so these counts
cannot estimate how often a server will vary.

## Why gopls results vary

Two things can change even with the same gopls binary and mutation seed. Look at the check IDs
before deciding whether to update a baseline.

**F1 fails at exit.** In 12 of 26 runs, gopls closed stdout after declaring a 139-byte frame
but before sending any of its body. In every case gopls had answered `shutdown`, lspcheck had sent
`exit` and the process exited with status 0. lspcheck saw the stream end before it took any steps
to stop the server. A successful process exit can pass L6 even when the output fails F1.

In complete runs we saw a 139-byte `window/logMessage` about session shutdown. gopls
[queues logs in the background](https://go.googlesource.com/tools/+/1f9922d1dcc5836d5c5bcb552c8fed230f885372/gopls/internal/protocol/context.go#44)
and [writes the header and body separately](https://go.googlesource.com/tools/+/24a65270771e7a9b6b3385b45eefaf454a2439d2/internal/jsonrpc2/stream.go#159).
Closing the connection between those writes would explain the trace. The header alone cannot
identify the missing message.

With the development build, comparing a run where F1 passed to one with this problem exits 1.

```console
REGRESSION   F1   MUST    PASS -> FAIL (truncated-body)
ERROR        J1   MUST    PASS -> ERROR
ERROR        J5   MUST    PASS -> ERROR
ERROR        J7   MUST    PASS -> ERROR
ERROR        K2   MUST    PASS -> ERROR
1 regression, 5 known failures, 4 errors, 32 unchanged
```

The four checks need to inspect every frame to pass. J2 found a duplicate reply elsewhere, so
its failure stands. No reply could have been hidden in zero body bytes, so checks such as K1
can still judge the replies they waited for. The [stock matrix](../ci/stock-servers/gopls.verdicts)
allows these observed verdicts. The errors prevent [portable baseline export](portable-baselines.md#when-a-baseline-is-refused).

**D1 loses coverage.** In 13 of the 16 mutation runs, gopls sent diagnostics for document version 10
and D1 passed. In one case the diagnostics arrived just after lspcheck sent version 11. D1 could
still use the text of version 10 because the notification named it. In the other three runs gopls
skipped version 10 and D1 had no informative positions to judge. LSP allows this. A change from
`PASS` to `N/E` alone exits 2.

### Repeat the gopls checks

We used gopls v0.24.0 and Go 1.27.3 on Linux x86-64 with lspcheck at `e5ddf07`. Run the
[command above](#repeating-the-release-checks) with `server=gopls` ten times without mutation
and sixteen times with `--mutate --mutation-seed 20261115 --mutation-cases 10`. Set
`GOPROXY=off` and use a fresh home, Go cache and output directory per run. We used up to
six concurrent runs, with the last six mutation runs sharing two cores. These counts describe
one machine and workload.

We repeated three runs of each kind with the build that records F1 causes. Two default runs had
the same truncated frame. One mutation run exercised D1 and two didn't. To check the comparison
above, use a default run where F1 passed as the baseline and one where F1 failed as the
current report. Keep all reports, including those that couldn't be exported.

The three mutation reports illustrate why a successful comparison alone can't establish stability.
Using one of the `N/E` runs as the reference and the `PASS` run as the repeat, `compare` showed
a gain and exited 0. The development build [refused the export](portable-baselines.md#confirm-repeat-runs)
in either order. Here the first report had no informative D1 positions.

```console
$ lspcheck baseline reference.json --confirm repeat.json --output baseline.json
lspcheck baseline: --confirm 1: D1 differs (N/E vs PASS)
```

## Method coverage and document requests

K1 can pass on both releases even when it judges fewer methods. For example, with the
[ZLS profile](../examples/profiles/zls.toml), ZLS 0.16.0 and 0.17.1 advertised workspace symbol
search and 0.15.0 didn't. Comparing 0.16.0 against a 0.15.0 baseline shows a gain. Reverse
the comparison and it exits 0 even with `--strict`. With
[`--require-k1-coverage`](regression-comparison.md#k1-method-coverage) it exits 2.

```console
$ lspcheck compare --require-k1-coverage zls-0.16.0.json zls-0.15.0.json
INCOMPLETE  current run did not recheck every K1 method in the baseline
CHANGED      K1   MUST    PASS -> PASS (lost coverage: workspace/symbol)
5 known failures, 1 changed, 36 unchanged
```

Two other examples show why it helps to check the individual rows.

- **LemMinX** from vscode-xml 0.31.0 added `textDocument/inlayHint` and
  `textDocument/semanticTokens/full` to K1's coverage compared with 0.29.2. D3 went from
  `PASS` to `N/E`. The newer server returned no formatting edits for the changed document
  with non-ASCII text, so D3 lacked a position that would test the encoding. That loss alone
  exits 2. In reverse, D3 gains coverage and only `--require-k1-coverage` blocks the two lost methods.
- **Ruff** 0.14.0 and 0.15.0 left the request about the closed file unanswered for 30 seconds
  (`closed:unanswered`). D4 passed on 0.16.0 and 0.17.4. Comparing 0.15.0 to 0.16.0 shows
  a fix. In reverse, the regression exits 1 with `--strict`. These samples don't identify
  the first release with the fix.

For comparison, the verdicts, failure causes and K1 methods stayed the same for
Marksman 2025-11-25 and 2026-12-18, lua-language-server 3.18.0 and 3.19.4, Texlab 5.23.1 and
5.26.0, and terraform-ls 0.36.0 and 0.39.1.

### Repeat the comparisons

We used the development build (`0.13.0-dev`) on Linux x86-64. Select the release through
`PATH` and run each version twice with the matching example profile and a fresh output path.
Use the [command above](#repeating-the-release-checks) without mutation. For Ruff, add
`--only D4,K1,L3,L4`. Keep the same lspcheck binary for both sides.

Compare every pair of distinct reports for the same server in both directions, including
repeat runs of the same version. Run `compare` with its defaults, with `--strict`, with
`--require-k1-coverage` and with both flags.
Across 34 reports and 1,168 comparisons, full reports and portable baselines agreed on the
findings and exit status. Two runs per version can miss intermittent changes.

## What the comparison can verify

The [settings recorded in each report](regression-comparison.md#run-settings) let the comparison
detect differences in timeouts, limits and the mutation plan. A matching record leaves other possible
causes open. Use the same trusted checkout for both runs and review changes to the profile and fixtures
before accepting a new baseline.

### Possible future content checks

Checking file contents would need an explicit opt-in. Even a digest can confirm a guess about a private
value. Keep digests out of comparison output. A single digest of the TOML would miss workspace changes
and command-line overrides.

A content check would need to normalise object keys and unordered sets such as allowed processes while
preserving ordered lists such as mutation operators. Include relative file names, bytes, empty directories
and executable bits. Inspect each [populated workspace](../src/checks.rs) before the server starts,
since a fixture can change between scenarios. Test the L9 substitution above and changes between
workspace copies while ignoring a relocated checkout.
