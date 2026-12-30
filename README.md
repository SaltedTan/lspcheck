# lspcheck

Test a language server from the command line without opening an editor. lspcheck starts your server
and checks how it speaks the [Language Server Protocol](https://microsoft.github.io/language-server-protocol/),
from startup and JSON-RPC replies to document positions and shutdown. Record a session to reproduce
a bug or compare two builds in CI.

[Install](#install) · [Quick start](#quick-start) · [Read the results](#verdicts) ·
[Example profiles](examples/profiles/README.md) · [CI](#in-ci) · [Contribute](#contributing)

## Quick start

[Install lspcheck](#install), then put your server's startup command after `--`. Use the command
that makes it speak LSP over standard input and output (stdio). With basedpyright on your
`PATH`, these two checks cover a request before initialisation and the server's shutdown reply.

```sh
lspcheck --only L1,L4 -- basedpyright-langserver --stdio
```

**No server installed?** With Node.js and npm on Linux or macOS, try the same checks in an
empty directory. npm downloads basedpyright for this command.

```sh
npm exec --package=basedpyright@1.40.2 -- lspcheck --only L1,L4 -- basedpyright-langserver --stdio
```

<details>
<summary>Try it with npm on Windows (PowerShell)</summary>

In an empty directory, install basedpyright locally and launch it through Node.js. Use an
absolute path to the script because the server starts in a temporary directory.

```powershell
npm.cmd install --prefix . --no-save basedpyright@1.40.2
lspcheck --only L1,L4 -- node "$PWD/node_modules/basedpyright/langserver.index.js" --stdio
```

For the later examples, use the same `node` command after `--`. You can also append `--` and
that command to a profile run to override its server command.

</details>

Here's the output with basedpyright 1.40.2 on Linux.

```text
lspcheck 0.12.0 — basedpyright-langserver --stdio
  FAIL  L1  SHOULD  Before initialize, a request gets ServerNotInitialized (-32002) and a notification no reply
                     got result "[]" instead of ServerNotInitialized
  PASS  L4  MUST    shutdown returns null (or an error) and the server keeps running until exit
2 checks: 1 pass, 1 fail (0 MUST, 1 SHOULD, 0 POLICY), 0 skipped, 0 not exercised, 0 errors
```

**Why does this exit 0?** The server returned an empty list before `initialize`. The protocol
recommends an error reply, so L1 reports a `SHOULD` failure. The required L4 check passed.
Add `--strict` just after `lspcheck` to make this run exit 1. Remove `--only L1,L4` for the
[full run](#full-example).

### Verdicts

| Result | How to read it |
| --- | --- |
| `PASS` | The rule held for the messages checked. |
| `FAIL` | The server broke the rule. Read the detail under the check ID or [record the exchange](#reproducing-a-failure). |
| `ERROR` | The result is inconclusive. Check the command, project files, timeouts and [inspection limits](#inspection-limits). |
| `SKIP` | Check whether the rule applies, the profile skips it or the scenario needs an option such as `--mutate`. |
| `N/E` | The check wasn't exercised. For example, D2 needs a diagnostics message that includes a document version. |

### Exit status

For a server run, a usage or report-writing error exits 2. Otherwise, read the table from the top
and use the first row that applies. [Comparison exit codes](docs/regression-comparison.md#exit-status)
depend on what changed.

| If the report contains… | Default | With `--strict` |
| --- | --- | --- |
| A failed `MUST` (a protocol requirement) | 1 | 1 |
| An `ERROR` | 2 | 2 |
| A failed `SHOULD` (a recommendation) or `POLICY` (a client expectation) | 0 | 1 |
| Only `PASS`, `SKIP` or `N/E` | 0 | 0 |

## Install

1. Download the archive for your platform from [v0.12.0](https://github.com/SaltedTan/lspcheck/releases/tag/v0.12.0).
2. Replace `FILE` below with the archive name. Check that the digest matches
   [SHA256SUMS](https://github.com/SaltedTan/lspcheck/releases/download/v0.12.0/SHA256SUMS) before extracting it.
3. Put `lspcheck` (`lspcheck.exe` on Windows) on your `PATH` and run `lspcheck --version`.

| Platform | Archive name ends in | Check the download |
| --- | --- | --- |
| Linux | `x86_64-unknown-linux-musl.tar.gz` or `aarch64-unknown-linux-musl.tar.gz` | `sha256sum FILE` |
| macOS | `aarch64-apple-darwin.tar.gz` (Apple silicon) or `x86_64-apple-darwin.tar.gz` (Intel) | `shasum -a 256 FILE` |
| Windows | `x86_64-pc-windows-msvc.zip` | `Get-FileHash FILE` in PowerShell |

<details>
<summary>Download and verify from a Linux or macOS terminal</summary>

Run this in an empty directory. The subshell stops if verification fails.

```sh
(
  set -eu
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64)  target=x86_64-unknown-linux-musl ;;
    Linux-aarch64) target=aarch64-unknown-linux-musl ;;
    Darwin-arm64)  target=aarch64-apple-darwin ;;
    Darwin-x86_64) target=x86_64-apple-darwin ;;
    *) echo "No prebuilt archive for this platform" >&2; exit 1 ;;
  esac
  v=0.12.0
  name=lspcheck-$v-$target
  base=https://github.com/SaltedTan/lspcheck/releases/download/v$v
  curl -fsSLO "$base/$name.tar.gz" -O "$base/SHA256SUMS"
  case "$target" in
    *darwin) shasum -a 256 --check --ignore-missing SHA256SUMS ;;
    *) sha256sum --check --ignore-missing SHA256SUMS ;;
  esac
  tar -xzf "$name.tar.gz"
  "./$name/lspcheck" --version
)
```

Copy the extracted `lspcheck` binary into a directory on your `PATH`. The Linux binaries are static.
To verify build provenance with the GitHub CLI, substitute your archive name in
`gh attestation verify lspcheck-0.12.0-x86_64-unknown-linux-musl.tar.gz --repo SaltedTan/lspcheck`.

</details>

With Rust 1.99 or later, you can also install from source.

```sh
cargo install --locked --git https://github.com/SaltedTan/lspcheck --tag v0.12.0
```

### Platforms

Linux, macOS and Windows support the same checks. How lspcheck
[finds and stops leftover processes](docs/running-checks.md#platforms) depends on the operating system.
If you're reading this in a release archive, open the
[online README](https://github.com/SaltedTan/lspcheck#readme) for the linked guides and profiles.

## Use

Run `lspcheck list` to find a check ID and its specification section. Use `lspcheck --help` for
options. Replace `./my-server --stdio` below with your server command, including any arguments it needs.

```sh
lspcheck -- ./my-server --stdio
lspcheck --only L4,L6 -- ./my-server --stdio
lspcheck --json report.json --junit report.xml --markdown summary.md -- ./my-server --stdio
```

Each scenario starts a fresh server in a temporary workspace. lspcheck resolves `./my-server`
from your current directory first. A bare name must be on your `PATH`. Use absolute paths for
scripts or configuration files you pass as arguments to the server. Server runs overwrite
[report files](docs/running-checks.md#reports-and-transcripts), so use fresh paths.

### Full example

In the [full basedpyright run](docs/running-checks.md#full-example), 34 of 42 checks passed and four
failed. The server didn't advertise selection ranges, so D6 was skipped. The three mutation checks
were also skipped because they need `--mutate`. [Look up a check by ID](docs/running-checks.md#what-the-checks-exercise).

### Profiles

If your server needs a project or editor settings, choose an [example profile](examples/profiles/README.md).
Each TOML file includes a tiny project. Install the listed tools, inspect the file and save the
raw TOML in your current directory. For example, with [basedpyright.toml](examples/profiles/basedpyright.toml),
K1 sends requests about a Python file to check whether the server handles the methods it advertises.

```sh
lspcheck --profile basedpyright.toml --only K1
```

If you used the npm demo on Linux or macOS, prefix this command and both replay steps below
with `npm exec --package=basedpyright@1.40.2 --`.

[Write your own profile](docs/profiles.md) to supply files, change timeouts or override settings.
To test recovery after edits, try [source mutation](docs/running-checks.md#source-mutation) (experimental).

### Reproducing a failure

Repeat the run with a fresh transcript directory. For the L1 example, the report points to
`trace/pre-initialize.jsonl`.

```sh
lspcheck --only L1 --transcripts trace -- basedpyright-langserver --stdio
lspcheck replay trace/pre-initialize.jsonl -- basedpyright-langserver --stdio
```

[Replay](docs/running-checks.md#replay) shows how replies changed. Rerun the check for a new verdict.
**Keep transcripts private.** They can contain entire files and settings. Only replay recordings you trust.
See [how to share evidence safely](SECURITY.md#sharing-evidence-safely).

### Inspection limits

An oversized frame or incomplete output can hide a reply. If you get `ERROR`, check the
[inspection limits](docs/running-checks.md#inspection-limits) before increasing a timeout.

### Compare with a baseline

To catch regressions while allowing known failures, save a report from a build you trust.

```sh
lspcheck --json reference.json -- ./my-server --stdio
```

A server run can exit 1 and still write a useful report. Investigate exit 2 before continuing.
Review the failures and coverage. If you accept them, export a [portable baseline](docs/portable-baselines.md)
to a new file.

```sh
lspcheck baseline reference.json --output baseline.json
```

Rebuild your server, then run the same checks with the same lspcheck binary.

```sh
lspcheck --json current.json -- ./my-server --stdio
lspcheck compare --strict baseline.json current.json
```

Repeating the full basedpyright run gave `4 known failures, 38 unchanged` and exited 0.
`compare --strict` flags new failures of any basis, including a [new cause](docs/regression-comparison.md#failure-causes)
on a check that already failed. Lost coverage can also [block CI](docs/regression-comparison.md#exit-status).
Check [warnings about changed settings](docs/regression-comparison.md#run-settings) before attributing a difference to the server.

For a local comparison you can pass `reference.json` directly. Keep full reports private.
A portable baseline omits commands, paths and diagnostics, but includes method names and run
settings. Review it before sharing.

### In CI

Use the [GitHub Actions example](examples/ci/README.md) to compare a pull request with a reviewed
baseline from its base commit. When upgrading, [replace the baseline first](examples/ci/README.md#upgrade-to-v0120).

<details>
<summary>Run checks directly on x86-64 Linux without a baseline</summary>

Add this step after building your server. Adjust the command after `--`. Add `--strict` before
`--` to fail the job on `SHOULD` and `POLICY` failures too.

```yaml
- name: Check the language server with lspcheck
  env:
    LSPCHECK_VERSION: 0.12.0
    LSPCHECK_SHA256: 3ba745cd257f855385a561711aba5f4da01f0efb5dd2417cf9e9b9cfd1bed7d3
  run: |
    name=lspcheck-$LSPCHECK_VERSION-x86_64-unknown-linux-musl
    curl -fsSLO "https://github.com/SaltedTan/lspcheck/releases/download/v$LSPCHECK_VERSION/$name.tar.gz"
    echo "$LSPCHECK_SHA256  $name.tar.gz" | sha256sum --check
    tar -xzf "$name.tar.gz"
    "$name/lspcheck" --json lspcheck.json --junit lspcheck.xml --markdown "$GITHUB_STEP_SUMMARY" \
      --transcripts lspcheck-transcripts -- ./build/my-server --stdio
```

</details>

## What it doesn't do

lspcheck checks protocol behaviour. It can't tell whether a hover is accurate or a definition points
to the right place. It doesn't certify servers, fuzz them or test editors.

## Contributing

[Run a passing and a failing check](CONTRIBUTING.md#run-your-first-check) with the bundled test server,
[trace the failure](docs/trace-l3.md) or browse [good first issues](https://github.com/SaltedTan/lspcheck/contribute).
If a verdict looks wrong, [report a small example](CONTRIBUTING.md#report-a-problem).
Follow the [code of conduct](CODE_OF_CONDUCT.md) and [report vulnerabilities privately](SECURITY.md).

## Development

The [contributor guide](CONTRIBUTING.md) covers building, testing and opening a pull request.
The [design](docs/design.md) explains the checks and the [stock-server matrix](ci/stock-servers/README.md)
tests them against real servers.

The examples above use [v0.12.0](https://github.com/SaltedTan/lspcheck/tree/v0.12.0).
The [development build](CHANGELOG.md#unreleased) includes the example profiles and a guide
to each check. Try these commands in an empty directory with basedpyright on your `PATH`.

```sh
lspcheck profile list
lspcheck profile show basedpyright > basedpyright.toml
# Review the profile before running its server command.
lspcheck --profile basedpyright.toml --brief --progress
lspcheck explain L1
```

[`--progress`](docs/running-checks.md#reports-and-transcripts) shows which scenario is running.
`--brief` keeps failures, errors and totals in the terminal. Add `--json report.json` to save every
result. If the server can't start, look for the cause above the check counts.

The development build also supports
[confirming repeat runs](docs/portable-baselines.md#confirm-repeat-runs),
[requiring K1 method coverage](docs/regression-comparison.md#k1-method-coverage)
and [shortening a failing mutation case](docs/running-checks.md#shorten-a-failure-in-the-development-build).

## Licence

Apache-2.0. See [LICENSE](LICENSE).

K2 validates against the LSP 3.17 meta-model (`vendor/lsp-3.17/metaModel.json`), © Microsoft Corporation, which is
licensed under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) and included unmodified; see
[its README](vendor/lsp-3.17/README.md) for the source.
