# Compare a pull request with a reviewed baseline

[compare.yml](compare.yml) runs lspcheck v0.9.0 against a server built from the proposed merge.
It reads `baseline.json` from the pull request's base commit. Editing that file in the pull request
doesn't change what the job compares against.

The example uses a Rust binary named `server` that takes `--stdio`. For another server, change the build
step and the command after `--` in both the workflow and the reference run below.

## Set up the first comparison

1. On a trusted checkout of the reference commit, install the [same Linux x86-64 release](../../README.md#install)
   the workflow pins. Check that `lspcheck --version` prints `lspcheck 0.9.0`.
2. Build and run the reference server from the repository root. Use a fresh directory for each run.

   ```sh
   cargo build --locked --release --bin server
   dir=$(mktemp -d)
   lspcheck --json "$dir/report.json" -- ./target/release/server --stdio
   ```

3. Inspect the verdicts. Exit 1 can still produce a useful report if you understand and accept each failure.
   Investigate exit 2 before continuing. Run the same build again and
   [compare the two reports](../../docs/regression-comparison.md). Check for intermittent differences
   in coverage, especially when testing a server that publishes diagnostics asynchronously.
4. Review the **entire JSON file** for private values before copying it to `baseline.json` at the root
   of the server repository. Commands, paths and failure details can contain sensitive data.
   If you can't share it with everyone who can read the repository, keep it private and adapt the
   workflow to use a trusted artifact. Never give a pull request access to a secret to fetch the report.
5. Land the reviewed baseline on the target branch first. Then copy [compare.yml](compare.yml)
   to `.github/workflows/compare.yml` in the server repository. The job needs the file on the base commit
   even when the pull request contains its own copy.

## Read the result

The job keeps the server log and current report in a temporary directory. It appends only the comparison
to the job summary. A clean comparison returns 0. With `--strict`, a new failure of any basis can fail
the job. Lost coverage or an inconclusive run requires investigation. See the
[exit rules](../../docs/regression-comparison.md#exit-status) for combinations of findings.

To check the setup, introduce a known fault in a test branch. Confirm that the summary identifies
the failing check even if you also replace the candidate's copy of `baseline.json`.
The candidate build and test share a runner with the comparison. Treat the workflow as a regression
check, keep its permissions read-only and review changes to the workflow itself.

Review baseline updates separately from the changes they accept. For a tool upgrade, first land a
second baseline under a new filename using the new binary on the reference server. Then update the
workflow's version, checksum and both baseline paths together. This keeps the old comparison working
until the matching report is available on the base branch.

The example uses the [v0.9.0 release](https://github.com/SaltedTan/lspcheck/releases/tag/v0.9.0),
which compares verdicts by check ID and requires two full reports from the same lspcheck version.
[Portable baselines](../../docs/portable-baselines.md) require a newer build. When upgrading, repeat
steps 2 and 3 with the new binary, then run
`lspcheck baseline "$dir/report.json" --output baseline-next.json`. Review the exported file in step 4
and keep the full report private. Use the same new binary and filename in CI.
