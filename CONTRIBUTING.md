# Contributing to lspcheck

Helpful contributions include a small example of a wrong verdict, a clearer explanation of a check, a
[server profile](examples/profiles/README.md), a test or a fix. You can open a focused pull request directly.
For a new check or a change to what counts as failure, [discussing an example](https://github.com/SaltedTan/lspcheck/issues/new/choose)
can help reviewers agree on the expected behaviour before you start coding.

Read the [code of conduct](CODE_OF_CONDUCT.md). [Report security vulnerabilities privately](SECURITY.md).
For a small first change, browse the [good first issues](https://github.com/SaltedTan/lspcheck/contribute).

## Report a problem

Search [existing issues](https://github.com/SaltedTan/lspcheck/issues) and use the
[bug report form](https://github.com/SaltedTan/lspcheck/issues/new?template=bug_report.yml) for a new problem.
Include the command, versions, check ID and detail line. For a wrong verdict, explain what evidence would
justify a different one. A failing check can also mean lspcheck correctly found a server bug.

Use a disposable project with invented data. **Transcripts can contain complete files and settings.** Share
only a short, sanitised excerpt. Read [how to share evidence safely](SECURITY.md#sharing-evidence-safely) before posting.

## Run your first check

Fork the repository, clone your fork and create a branch from `main`. Install [rustup](https://rustup.rs/)
and your platform's Rust build prerequisites. The [pinned toolchain](rust-toolchain.toml) includes rustfmt
and Clippy. The Unix test suite also uses Python 3 and standard shell utilities.

From the repository root, build both binaries and run L3 against the bundled stand-in server.

```sh
cargo build --locked --all-features
target/debug/lspcheck --only L3 -- target/debug/lspcheck-standin
target/debug/lspcheck --only L3 -- target/debug/lspcheck-standin --fault reinitialize
```

On Windows, add `.exe` to both binary names. The first run should pass. The second should fail L3
because the server accepts a second `initialize` request. L3 is a `POLICY` check, so the command still exits
with status 0 unless you add `--strict` before `--only`.

[Trace the failed L3 check](docs/trace-l3.md) to match the request to its reply and replay it against the clean stand-in.

## Change a check

The [design](docs/design.md) explains the checks and their evidence. The [source map](AGENTS.md) lists the
relevant modules.

- State the rule, link to the specification where applicable and identify its basis (`MUST`, `SHOULD` or
  `POLICY`). Reserve `FAIL` for an observed violation. If a request couldn't be delivered or a reply might
  have been missed, explain the uncertainty with `ERROR`.
- Give each new check a fault in [the stand-in](src/bin/standin.rs) and a [CLI test](tests/standin.rs).
  Show the clean server passing, the fault failing and any unusual but legal behaviour passing.
- For a regression, run the new test against the commit before the fix and again with the fix. Check that it
  fails for the expected reason. Use handshakes to order events and give every wait a deadline.
- For a new check or an intended verdict change, follow the [stock-server baseline guide](ci/stock-servers/README.md).
  Explain differences from the transcripts before changing expected results. Leave outreach about the project's
  stock-server findings to the maintainer.

## Verify your change

Run a focused test while iterating, then the full suite. For example, this filter runs the clean-server test.

```sh
cargo test --locked --all-features --test standin the_clean_standin_passes_every_check
cargo fmt --check
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
```

CI tests Linux, macOS and Windows. Check platform-specific code with Clippy as well. These commands cover
the other two targets from Linux. On another host, include `x86_64-unknown-linux-gnu` for Linux.

```sh
rustup target add x86_64-apple-darwin x86_64-pc-windows-gnu
cargo clippy --locked --all-targets --all-features --target x86_64-apple-darwin -- -D warnings
cargo clippy --locked --all-targets --all-features --target x86_64-pc-windows-gnu -- -D warnings
```

If you couldn't run a check, say which one and why in the pull request. Cross-target Clippy checks compilation.
The platform's CI runner exercises the behaviour.

## Open a pull request

Keep the change focused and target `main`. Start the title with the type of change and an optional scope,
as in `fix(session): preserve a late reply` or `docs: explain the L3 example`.
For user-visible changes, update the [README](README.md), the
[design and its status](docs/design.md) and [Unreleased](CHANGELOG.md#unreleased). Match the copyright and
SPDX header of existing source files when adding a new one.

Use the [pull request template](.github/pull_request_template.md) even when submitting from the command line.
Keep the three headings in order and fill in each section. One sentence per section is fine for a small change.
Describe the reason, the effect on users or verdicts, any risks and what you verified. The description check
runs again when you edit the PR body. You can fix it without pushing another commit.

GitHub may ask a maintainer to approve the first workflow run from your fork. There is no need to push again.
The `integration` check runs the [stock-server matrix](ci/stock-servers/README.md) for changes to the source,
profiles, dependencies, toolchain or matrix itself. Changes to either release workflow also trigger a dry run
that builds and checks the archives without publishing them. Documentation outside those paths skips both.

Watch for review comments and failed checks. Push follow-up commits to the same branch. CI must pass before
merge. The maintainer merges changes to workflows, dependencies and the pinned toolchain.
