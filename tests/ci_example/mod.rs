// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Exercise the downstream Actions example offline. Supply the two checkouts
//! and the built binaries, then run the comparison step as written.

use super::{LSPCHECK, STANDIN, output_with_watchdog};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const EARLIER: &str = "Earlier step output\n";
const SERVER: &str = "./target/release/server";

fn compare_step() -> String {
    let workflow = include_str!("../../examples/ci/compare.yml");
    let step = workflow.split_once("- name: Compare with the reviewed baseline\n").expect("compare step").1;
    let step = step.split("\n      - ").next().unwrap();
    assert!(step.contains("working-directory: candidate\n"));
    let run = step.split_once("run: |\n").expect("compare shell").1;
    run.lines().map(|line| line.strip_prefix("          ").unwrap_or(line)).collect::<Vec<_>>().join("\n")
}

#[test]
fn example_reads_the_reviewed_baseline_from_the_base_commit() {
    let workflow = include_str!("../../examples/ci/compare.yml");
    assert!(workflow.contains("on:\n  pull_request:\n"));
    assert!(workflow.contains("permissions:\n  contents: read\n"));
    assert_eq!(workflow.matches("persist-credentials: false").count(), 2);
    assert!(workflow.contains("LSPCHECK_BASELINE: baseline.json\n"));
    let reference = workflow.split("      - name: ").find(|step| step.contains("path: reference\n")).unwrap();
    assert!(reference.contains("ref: ${{ github.event.pull_request.base.sha }}\n"));
    assert!(reference.contains("sparse-checkout: ${{ env.LSPCHECK_BASELINE }}\n"));
    assert!(reference.contains("sparse-checkout-cone-mode: false\n"));
    assert!(compare_step().contains("lspcheck compare --strict"));
}

fn expect(cmd: &mut Command, status: i32) -> std::process::Output {
    let out = output_with_watchdog(cmd);
    assert_eq!(out.status.code(), Some(status), "{out:?}");
    out
}

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("candidate").join(SERVER);
        fs::create_dir_all(server.parent().unwrap()).unwrap();
        fs::create_dir(dir.path().join("reference")).unwrap();
        // Keep the example's server command identical for both reports.
        fs::write(&server, "#!/bin/sh\n[ \"$1\" = --stdio ] || exit 64\nexec \"$STANDIN\" --fault \"$FAULT\"\n")
            .unwrap();
        fs::set_permissions(server, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.path().join("summary.md"), EARLIER).unwrap();
        Self(dir)
    }

    fn command(&self, binary: &str, fault: &str) -> Command {
        let mut cmd = Command::new(binary);
        cmd.current_dir(self.0.path().join("candidate")).env("STANDIN", STANDIN).env("FAULT", fault);
        cmd.env("TMPDIR", self.0.path());
        cmd
    }

    fn baseline(&self, checkout: &str, fault: &str) {
        let dir = self.0.path().join(checkout);
        let report = dir.join("full.json");
        let mut cmd = self.command(LSPCHECK, fault);
        expect(cmd.arg("--json").arg(&report).args(["--", SERVER, "--stdio"]), 1);
        expect(Command::new(LSPCHECK).arg("baseline").arg(report).arg("--output").arg(dir.join("baseline.json")), 0);
    }

    fn run_step(&self, fault: &str, status: i32) -> String {
        let root = self.0.path();
        let summary = root.join("summary.md");
        let bin = Path::new(LSPCHECK).parent().unwrap();
        let path = std::env::var_os("PATH").unwrap();
        let paths = std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path));
        let mut cmd = self.command("bash", fault);
        cmd.args(["--noprofile", "--norc", "-e", "-c"]).arg(compare_step());
        cmd.env("PATH", std::env::join_paths(paths).unwrap()).env("GITHUB_WORKSPACE", root);
        cmd.env("GITHUB_STEP_SUMMARY", &summary).env("LSPCHECK_BASELINE", "baseline.json");
        let out = expect(&mut cmd, status);
        let text = fs::read_to_string(summary).unwrap();
        let appended = text.strip_prefix(EARLIER).expect("overwrote the existing summary");
        if status == 2 {
            assert!(String::from_utf8_lossy(&out.stderr).contains("no reviewed baseline.json"));
        } else {
            assert!(appended.contains(&format!("**Exit {status}**")), "{text}");
            for private in [root.to_str().unwrap(), STANDIN, SERVER, "PRIVATE"] {
                assert!(!appended.contains(private), "summary contains {private:?}");
            }
        }
        appended.to_owned()
    }
}

#[test]
fn known_j2_failure_exits_zero_and_appends_a_summary() {
    let f = Fixture::new();
    f.baseline("reference", "reply-twice");
    fs::write(f.0.path().join("candidate/baseline.json"), "PRIVATE").unwrap();
    let summary = f.run_step("reply-twice", 0);
    assert!(summary.contains("known failure"), "{summary}");
}

#[test]
fn a_new_j2_cause_fails_even_when_the_proposed_baseline_accepts_it() {
    let f = Fixture::new();
    f.baseline("reference", "reply-twice");
    f.baseline("candidate", "reply-unsent-id");
    let summary = f.run_step("reply-unsent-id", 1);
    assert!(summary.contains("J2") && summary.contains("unsent-id") && summary.contains("new failure"), "{summary}");
}

#[test]
fn a_missing_reviewed_baseline_exits_two_and_leaves_the_summary_alone() {
    let f = Fixture::new();
    assert_eq!(f.run_step("reply-twice", 2), "");
}
