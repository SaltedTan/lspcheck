# Compare a pull request with a reviewed baseline

[compare.yml](compare.yml) runs lspcheck v0.9.0 against a server built from the proposed merge.
It reads `baseline.json` from the pull request's base commit. Editing that file in the pull request
doesn't change what the job compares against. This pin uses a full report. To share less data,
[upgrade to portable baselines](#upgrade-to-portable-baselines) with lspcheck v0.10.0 or later.

The example uses a Rust binary named `server` that takes `--stdio`. For another server, change the build
step and the command after `--` in both the workflow and the reference run below.

## Set up the first comparison

1. On a trusted checkout of the reference commit, install the
   [Linux x86-64 release](https://github.com/SaltedTan/lspcheck/releases/tag/v0.9.0) pinned in
   [compare.yml](compare.yml). Check that `lspcheck --version` prints `lspcheck 0.9.0`.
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

   ```sh
   lspcheck --json "$dir/second.json" -- ./target/release/server --stdio
   lspcheck compare --strict "$dir/report.json" "$dir/second.json"
   ```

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

Review baseline updates separately from the changes they accept. Never refresh the baseline in the
pull request job.

## Upgrade to portable baselines

The job always reads the file from the base commit. Use a new filename so the existing job can
continue comparing full reports until the portable baseline is available.

1. On a trusted checkout of the reference commit, [install lspcheck 0.10.0](../../README.md#install).
   Repeat steps 2 and 3 above with that binary. Keep the full reports private. Export the reviewed run
   and compare it with the second run using the same binary.

   ```sh
   lspcheck baseline "$dir/report.json" --output baseline-next.json
   lspcheck compare --strict baseline-next.json "$dir/second.json"
   ```

2. Review the check count and accepted failures. The [portable file](../../docs/portable-baselines.md)
   still reveals the checks, platform, limits and any mutation seed. Merge just the reviewed
   `baseline-next.json` into the target branch. Leave the existing file and workflow in place.
3. In a second pull request, change the three values under `env` in [compare.yml](compare.yml).
   Set `LSPCHECK_BASELINE` to `baseline-next.json`, `LSPCHECK_VERSION` to `"0.10.0"` and
   `LSPCHECK_SHA256` to the verified digest of `lspcheck-0.10.0-x86_64-unknown-linux-musl.tar.gz`
   from the [release checksums](https://github.com/SaltedTan/lspcheck/releases/download/v0.10.0/SHA256SUMS).
4. Check the comparison summary before removing the old file. A known failure can now fail CI
   if J2, J5 or K2 reports a [new cause](../../docs/regression-comparison.md#failure-causes).
