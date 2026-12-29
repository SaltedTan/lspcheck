# Compare a pull request with a reviewed baseline

[compare.yml](compare.yml) runs lspcheck v0.11.0 against a server built from the proposed merge.
It reads a [portable baseline](../../docs/portable-baselines.md) from the pull request's base commit.
Editing `baseline.json` in the pull request doesn't change what the job compares against.
For J4, L5 and R1 failure causes, [upgrade to v0.12.0](#upgrade-to-v0120).

The example uses a Rust binary named `server` that takes `--stdio`. For another server, change the build
step and the command after `--` in both the workflow and the reference run below.

## Set up the first comparison

1. On a trusted checkout of the reference commit, [install](../../README.md#install) the Linux x86-64
   release pinned in [compare.yml](compare.yml). Verify the archive against the
   [release checksums](https://github.com/SaltedTan/lspcheck/releases/download/v0.11.0/SHA256SUMS)
   and check that `lspcheck --version` prints `lspcheck 0.11.0`.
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
   coverage or failure causes between runs. Inspect `$dir/baseline.json` before sharing it. The file
   omits commands, paths and diagnostics. It includes the platform, checks, run settings, any mutation
   seed and the names of methods K1 judged. These names can reveal which features your server offers.
   Never give a pull request access to a secret to fetch a private report.
5. Copy only `$dir/baseline.json` to `baseline.json` at the repository root. Merge that file into the
   target branch first. Then copy [compare.yml](compare.yml) to `.github/workflows/compare.yml` in
   the server repository. The job needs the reviewed file on the base commit.

## Read the result

The job keeps the server log and current report in a temporary directory. It appends only the comparison
to the job summary. A clean comparison returns 0. With `--strict`, a new failure of any basis can fail
the job. The comparison is incomplete if a check disappears or the run is inconclusive. See the
[exit rules](../../docs/regression-comparison.md#exit-status) for combinations of findings.

For example, if hover already fails K1 and completion starts returning `MethodNotFound` too, the
summary lists `textDocument/completion` as a new cause and the job exits 1. If the server stops
advertising completion, the summary shows [lost method coverage](../../docs/regression-comparison.md#k1-method-coverage).
If K1 still passes on other methods, the change in coverage alone won't fail the job.

To check the setup, introduce a known fault in a test branch. Confirm that the summary identifies
the failing check even if you also replace the candidate's copy of `baseline.json`.
The candidate build and test share a runner with the comparison. Treat the workflow as a regression
check, keep its permissions read-only and review changes to the workflow itself.

Review baseline updates separately from the changes they accept. Never refresh the baseline in the
pull request job.

## Upgrade to v0.12.0

In v0.12.0, `lspcheck compare` exits 2 if you give it a v0.11.0 portable baseline. The workflow
reads the file from the base commit, so use two pull requests to keep comparisons running during
the upgrade.

1. **Add the new baseline.** On a trusted checkout of the reference commit, install v0.12.0 and
   verify the Linux x86-64 archive against the [v0.12.0 checksums](https://github.com/SaltedTan/lspcheck/releases/download/v0.12.0/SHA256SUMS).
   Confirm `lspcheck --version` prints `lspcheck 0.12.0`. Follow [steps 2–4](#set-up-the-first-comparison)
   with that binary. Review the [failure causes](../../docs/regression-comparison.md#failure-causes),
   including any J4, L5 and R1 failures. Save the exported file at the repository root under a new
   name such as `baseline-0.12.0.json`. Merge only that file into the target branch. Leave the
   existing baseline and workflow in place.
2. **Switch the workflow.** Set `LSPCHECK_VERSION` to `0.12.0`, `LSPCHECK_SHA256` to the digest for
   `lspcheck-0.12.0-x86_64-unknown-linux-musl.tar.gz` from the same checksums, and `LSPCHECK_BASELINE`
   to the new filename. Keep your build and server commands. Check the comparison summary before
   removing the old baseline.

## Upgrade to portable baselines

If you use a full report with v0.9.0, follow the [same steps](#upgrade-to-v0120) to move directly to
v0.12.0. Keep the full report private. Review the [K1 method names](../../docs/regression-comparison.md#k1-method-coverage)
before sharing the new baseline.
