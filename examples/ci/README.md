# Compare a pull request with a reviewed baseline

[compare.yml](compare.yml) runs lspcheck v0.10.0 against a server built from the proposed merge.
It reads a [portable baseline](../../docs/portable-baselines.md) from the pull request's base commit.
Editing `baseline.json` in the pull request doesn't change what the job compares against.
For K1 failure causes and method coverage, [upgrade to v0.11.0](#upgrade-to-v0110).

The example uses a Rust binary named `server` that takes `--stdio`. For another server, change the build
step and the command after `--` in both the workflow and the reference run below.

## Set up the first comparison

1. On a trusted checkout of the reference commit, [install](../../README.md#install) the Linux x86-64
   release pinned in [compare.yml](compare.yml). Verify the archive against the
   [release checksums](https://github.com/SaltedTan/lspcheck/releases/download/v0.10.0/SHA256SUMS)
   and check that `lspcheck --version` prints `lspcheck 0.10.0`.
2. Build and run the reference server from the repository root. Keep the full reports private.

   ```sh
   cargo build --locked --release --bin server
   dir=$(mktemp -d)
   lspcheck --json "$dir/report.json" -- ./target/release/server --stdio
   ```

3. Inspect the verdicts. Exit 1 can still produce a useful report if you understand and accept each failure.
   Investigate exit 2 before continuing. Export the reviewed run, then check that the same build gives
   a stable result on a second run.

   ```sh
   lspcheck baseline "$dir/report.json" --output "$dir/baseline.json"
   lspcheck --json "$dir/second.json" -- ./target/release/server --stdio
   lspcheck compare --strict "$dir/baseline.json" "$dir/second.json"
   ```

4. Review how many checks the export includes and which failures it accepts. Investigate changes in
   coverage or failure causes between runs. Inspect `$dir/baseline.json` before sharing it. It omits
   commands, paths and diagnostics but still records the platform, checks, run settings and any mutation
   seed. Never give a pull request access to a secret to fetch a private report.
5. Copy only `$dir/baseline.json` to `baseline.json` at the repository root. Merge that file into the
   target branch first. Then copy [compare.yml](compare.yml) to `.github/workflows/compare.yml` in
   the server repository. The job needs the reviewed file on the base commit.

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

## Upgrade to v0.11.0

A v0.10.0 portable baseline cannot be used with v0.11.0. The workflow reads the file from the base
commit, so use two pull requests to keep comparisons running during the upgrade.

1. **Add the new baseline.** On a trusted checkout of the reference commit, install v0.11.0 and
   verify the Linux x86-64 archive against the [v0.11.0 checksums](https://github.com/SaltedTan/lspcheck/releases/download/v0.11.0/SHA256SUMS).
   Confirm `lspcheck --version` prints `lspcheck 0.11.0`. Run [steps 2–4](#set-up-the-first-comparison)
   with that binary. Review the [K1 method names](../../docs/regression-comparison.md#k1-method-coverage)
   before sharing them. Merge only the exported file into the target branch under a new name at
   the repository root, such as `baseline-0.11.0.json`. Leave the existing baseline and workflow in place.
2. **Switch the workflow.** Set `LSPCHECK_VERSION` to `0.11.0`, `LSPCHECK_SHA256` to the digest for
   `lspcheck-0.11.0-x86_64-unknown-linux-musl.tar.gz` from the same checksums, and `LSPCHECK_BASELINE`
   to the new filename. Keep your build and server commands. Check the comparison summary before
   removing the old baseline.

## Upgrade to portable baselines

If you use a full report with v0.9.0, you can follow the [same steps](#upgrade-to-v0110) to move
directly to v0.11.0. Keep the full report private. Review the [failure causes](../../docs/regression-comparison.md#failure-causes)
for J2, J5, K1 and K2 when accepting the new baseline.
