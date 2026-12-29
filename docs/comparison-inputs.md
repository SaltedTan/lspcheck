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
