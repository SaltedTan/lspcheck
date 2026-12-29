#!/usr/bin/env python3
# Copyright 2026 The lspcheck Authors.
# SPDX-License-Identifier: Apache-2.0

"""Exercise the integration check's scripts on fixture merges and job results."""

import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest


HERE = Path(__file__).absolute().parent
WORKFLOWS = HERE.parents[1] / ".github" / "workflows"
FILES = [
    "src/main.rs",
    "src/bin/standin.rs",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "examples/profiles/gopls.toml",
    "ci/stock-servers/compare",
    ".github/workflows/stock-servers.yml",
    ".github/workflows/release.yml",
    ".github/workflows/release-build.yml",
    ".github/workflows/ci.yml",
    "README.md",
    "docs/design.md",
    "tests/standin.rs",
]
RELEASE = {".github/workflows/release.yml", ".github/workflows/release-build.yml"}
NEITHER = {".github/workflows/ci.yml", "README.md", "docs/design.md", "tests/standin.rs"}


class ChangesTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.git("init", "--quiet", "--initial-branch=main")
        for file in FILES:
            self.write(file, f"{file}\n" * 20)
        self.commit()
        self.git("switch", "--quiet", "--create", "pr")

    def git(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env |= {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
        identity = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid"]
        return subprocess.run(["git", *identity, *args], cwd=self.root, env=env,
                              check=True, capture_output=True, text=True, timeout=30).stdout

    def write(self, file, text):
        path = self.root / file
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def commit(self):
        self.git("add", "--all")
        self.git("commit", "--quiet", "--message=change")

    def merge(self):
        """Merge the pull request into main, as GitHub's refs/pull/N/merge does."""
        self.git("switch", "--quiet", "main")
        self.git("merge", "--quiet", "--no-ff", "--message=merge", "pr")

    def run_changes(self, commit="HEAD", cwd=None):
        return subprocess.run([str(HERE / "changes"), commit], cwd=cwd or self.root,
                              capture_output=True, text=True, timeout=30)

    def assert_changes(self, stock, release):
        result = self.run_changes()
        self.assertEqual(result.returncode, 0, result.stderr)
        expected = f"stock-servers={str(stock).lower()}\nrelease={str(release).lower()}\n"
        self.assertEqual(result.stdout, expected)

    def test_each_file_calls_for_its_workflow(self):
        start = self.git("rev-parse", "main").strip()
        for file in FILES:
            for change in ("edit", "delete"):
                with self.subTest(file=file, change=change):
                    self.git("switch", "--quiet", "--force-create", "main", start)
                    self.git("switch", "--quiet", "--force-create", "pr")
                    if change == "edit":
                        self.write(file, "changed\n")
                    else:
                        (self.root / file).unlink()
                    self.commit()
                    self.merge()
                    self.assert_changes(file not in RELEASE | NEITHER, file in RELEASE)

    def test_both_workflows(self):
        self.write("src/new.rs", "new\n")
        self.write(".github/workflows/release.yml", "changed\n")
        self.commit()
        self.merge()
        self.assert_changes(True, True)

    def test_a_similar_name_calls_for_neither(self):
        self.write("srcs/main.rs", "new\n")
        self.write("docs/src/main.rs", "new\n")
        self.write("docs/Cargo.toml", "new\n")
        self.commit()
        self.merge()
        self.assert_changes(False, False)

    def test_renames_count_on_both_sides(self):
        self.git("mv", "src/main.rs", "docs/main.rs")
        self.git("mv", "README.md", ".github/workflows/release-build.yml", "--force")
        self.commit()
        self.merge()
        self.assert_changes(True, True)

    def test_an_earlier_commit_counts(self):
        self.write("src/main.rs", "changed\n")
        self.commit()
        self.write("README.md", "changed\n")
        self.commit()
        self.merge()
        self.assert_changes(True, False)

    def test_changes_on_the_base_branch_do_not_count(self):
        self.write("README.md", "changed\n")
        self.commit()
        self.git("switch", "--quiet", "main")
        self.write("src/main.rs", "changed\n")
        self.commit()
        self.merge()
        self.assert_changes(False, False)

    def test_a_checkout_of_depth_two_suffices_and_one_fails(self):
        self.write("src/main.rs", "changed\n")
        self.commit()
        self.write("docs/design.md", "changed\n")
        self.commit()
        self.merge()
        for depth in (1, 2):
            with self.subTest(depth=depth), tempfile.TemporaryDirectory() as clone:
                self.git("clone", "--quiet", f"--depth={depth}", self.root.as_uri(), clone)
                result = self.run_changes(cwd=clone)
                if depth == 1:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, "")
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout, "stock-servers=true\nrelease=false\n")

    def test_errors_fail(self):
        self.write("README.md", "changed\n")
        self.commit()
        for commit in ("HEAD", "missing"):  # Not a merge commit; not a commit.
            with self.subTest(commit=commit):
                result = self.run_changes(commit)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")

    def test_a_failing_diff_fails(self):
        self.write("src/main.rs", "changed\n")
        self.commit()
        self.merge()
        tree = self.git("rev-parse", "HEAD^1:src").strip()
        (self.root / ".git" / "objects" / tree[:2] / tree[2:]).unlink()
        result = self.run_changes()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")

    def test_the_stock_paths_match_the_push_filter(self):
        workflow = (WORKFLOWS / "stock-servers.yml").read_text()
        block = re.search(r"^    paths:\n((?:      - .*\n)+)", workflow, re.M)[1]
        filters = [p.removesuffix("/**") for p in re.findall(r'- "(.*)"', block)]
        script = (HERE / "changes").read_text()
        paths = re.search(r"^changed stock-servers((?: \\\n  \S+)+)$", script, re.M)[1]
        self.assertEqual(paths.replace("\\", "").split(), filters)


class VerdictTests(unittest.TestCase):
    def passes(self, changes, stock, release):
        result = subprocess.run(
            [str(HERE / "verdict"), changes, "stock-servers", *stock, "release", *release],
            capture_output=True, text=True, timeout=10)
        self.assertEqual("::error::" in result.stdout, result.returncode != 0, result.stdout)
        return result.returncode == 0

    def test_only_a_needed_success_or_an_unneeded_skip_passes(self):
        good = {("true", "success"), ("false", "skipped")}
        for needed in ("true", "false", ""):
            for outcome in ("success", "failure", "cancelled", "skipped", ""):
                workflow = (needed, outcome)
                for other in good:
                    with self.subTest(workflow=workflow, other=other):
                        self.assertEqual(self.passes("success", workflow, other), workflow in good)
                        self.assertEqual(self.passes("success", other, workflow), workflow in good)

    def test_a_failed_detection_never_passes(self):
        for changes in ("failure", "cancelled", "skipped", ""):
            for workflow in (("true", "success"), ("false", "skipped"), ("", "skipped")):
                with self.subTest(changes=changes, workflow=workflow):
                    self.assertFalse(self.passes(changes, workflow, workflow))


if __name__ == "__main__":
    unittest.main()
