// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Runs the lspcheck binary against the stand-in server: clean, every check
//! passes; with each fault, the check that exists to catch it fails, and
//! lawful-but-unusual behaviour fails nothing.

#![cfg(feature = "standin")]

#[cfg(target_os = "linux")]
mod ci_example;

use lspcheck::message::{Kind, Message};
use lspcheck::transport::{Chunk, FrameReader};
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::Command;
use std::time::{Duration, Instant};

const LSPCHECK: &str = env!("CARGO_BIN_EXE_lspcheck");
const STANDIN: &str = env!("CARGO_BIN_EXE_lspcheck-standin");
/// No run should take this long; a hang fails the test instead of the job.
const WATCHDOG: Duration = Duration::from_secs(90);

/// Capture output in files so a full pipe can't block exit while the watchdog
/// polls. This also keeps the watchdog independent of output-reader threads.
fn output_with_watchdog(cmd: &mut Command) -> std::process::Output {
    let stdout = tempfile::NamedTempFile::new().unwrap();
    let stderr = tempfile::NamedTempFile::new().unwrap();
    cmd.stdout(stdout.reopen().unwrap()).stderr(stderr.reopen().unwrap());
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return std::process::Output {
                status,
                stdout: std::fs::read(stdout.path()).unwrap(),
                stderr: std::fs::read(stderr.path()).unwrap(),
            };
        }
        if started.elapsed() > WATCHDOG {
            let _ = child.kill();
            panic!("command ran longer than {WATCHDOG:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn killing_lspcheck_stops_the_server_and_its_children() {
    // The server and a child of its own each hold a connection, which ends
    // exactly when the process holding it is gone.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut lspcheck = Command::new(LSPCHECK)
        .args(["--only", "L8", "--startup-timeout", "60", "--", STANDIN, "--hold-connections", &address])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for connection in listener.incoming().take(2) {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut lines = std::io::BufRead::lines(std::io::BufReader::new(connection.unwrap()));
                let _ = tx.send(lines.next().and_then(Result::ok));
                // An end or a reset: the process is gone either way.
                let _ = tx.send(lines.next().and_then(Result::ok));
            });
        }
    });
    let started: Vec<_> = (0..2).map(|_| rx.recv_timeout(Duration::from_secs(45))).collect();
    lspcheck.kill().unwrap();
    lspcheck.wait().unwrap();
    assert_eq!(started, vec![Ok(Some("started".to_string())); 2]);
    // Left alone, they would go on for longer than this waits.
    for _ in 0..2 {
        assert_eq!(rx.recv_timeout(Duration::from_secs(30)), Ok(None), "the server or its child outlived lspcheck");
    }
}

#[test]
fn watchdog_capture_doesnt_block_on_large_output() {
    // LSP lifecycle input makes the stand-in emit over a pipe's capacity on
    // exit. The capture must let it finish and retain the final bytes too.
    let input = tempfile::NamedTempFile::new().unwrap();
    let messages = [
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}),
        serde_json::json!({"jsonrpc": "2.0", "method": "exit"}),
    ];
    let bytes: Vec<u8> =
        messages.iter().flat_map(|m| lspcheck::transport::encode(&serde_json::to_vec(m).unwrap())).collect();
    std::fs::write(input.path(), bytes).unwrap();
    let mut cmd = Command::new(STANDIN);
    cmd.args(["--fault", "exit-flood"]).stdin(input.reopen().unwrap());
    let out = output_with_watchdog(&mut cmd);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.len() > 1024 * 1024);
    assert!(out.stdout.ends_with(b"goodbye\n"));
}

struct Run {
    status: i32,
    verdicts: BTreeMap<String, String>,
    stdout: String,
    /// The JSON report.
    report: Value,
    /// What the server wrote to stderr, from every transcript.
    server_stderr: String,
    /// What lspcheck wrote to stderr.
    stderr: String,
    took: Duration,
}

/// Runs `lspcheck [lspcheck_args] -- <server>` with a watchdog.
fn run_command(lspcheck_args: &[&str], server: &[&str], cwd: Option<&std::path::Path>) -> Run {
    let dir = tempfile::tempdir().unwrap();
    run_command_in(lspcheck_args, server, cwd, dir.path().join("t"))
}

/// The same, with the transcripts directory chosen by the caller.
fn run_command_in(
    lspcheck_args: &[&str],
    server: &[&str],
    cwd: Option<&std::path::Path>,
    transcripts: std::path::PathBuf,
) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    let mut cmd = Command::new(LSPCHECK);
    // Defaults the caller can override.
    for (flag, value) in [("--timeout", "5"), ("--startup-timeout", "5"), ("--exit-timeout", "2")] {
        if !lspcheck_args.contains(&flag) {
            cmd.args([flag, value]);
        }
    }
    cmd.args(lspcheck_args).arg("--json").arg(&report).arg("--transcripts").arg(&transcripts).arg("--").args(server);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let started = Instant::now();
    let out = output_with_watchdog(&mut cmd);
    let took = started.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let text = std::fs::read_to_string(&report).unwrap_or_else(|e| {
        panic!("no report ({e}); stdout:\n{stdout}\nstderr:\n{}", String::from_utf8_lossy(&out.stderr))
    });
    let json: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["schema"], "lspcheck-report-v1");
    let verdicts = json["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_str().unwrap().to_string(), r["verdict"].as_str().unwrap().to_string()))
        .collect();
    let mut server_stderr = String::new();
    if let Ok(entries) = std::fs::read_dir(&transcripts) {
        for entry in entries {
            let path = entry.unwrap().path();
            if !path.is_file() {
                continue;
            }
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                let event = serde_json::from_str::<Value>(line)
                    .unwrap_or_else(|e| panic!("{}: bad transcript line {line}: {e}", path.display()));
                if event["dir"] == "err" {
                    server_stderr.push_str(event["data"].as_str().unwrap_or(""));
                }
            }
        }
    }
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    Run { status: out.status.code().unwrap_or(-1), verdicts, stdout, report: json, server_stderr, stderr, took }
}

fn run(standin_args: &[&str], lspcheck_args: &[&str]) -> Run {
    let server: Vec<&str> = std::iter::once(STANDIN).chain(standin_args.iter().copied()).collect();
    run_command(lspcheck_args, &server, None)
}

/// Like [`run`], but keeps the transcripts directory alive and returns it.
fn run_with_transcripts(standin_args: &[&str], lspcheck_args: &[&str]) -> (Run, std::path::PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let server: Vec<&str> = std::iter::once(STANDIN).chain(standin_args.iter().copied()).collect();
    let t = dir.path().join("t");
    (run_command_in(lspcheck_args, &server, None, t.clone()), t, dir)
}

/// Runs `lspcheck replay <transcript> [args] -- <server>` with a watchdog.
fn replay(transcript: &std::path::Path, lspcheck_args: &[&str], server: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(LSPCHECK);
    // The subcommand comes first: top-level flags don't parse before it.
    cmd.arg("replay").arg(transcript);
    for (flag, value) in [("--timeout", "5"), ("--exit-timeout", "5")] {
        if !lspcheck_args.contains(&flag) {
            cmd.args([flag, value]);
        }
    }
    cmd.args(lspcheck_args).arg("--").args(server);
    output_with_watchdog(&mut cmd)
}

/// The workspace a transcript was recorded in.
fn recorded_workspace(transcript: &std::path::Path) -> std::path::PathBuf {
    for line in std::fs::read_to_string(transcript).unwrap().lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if let Some(p) = v["workspace"].as_str() {
            return std::path::PathBuf::from(p);
        }
    }
    panic!("no workspace line in {}", transcript.display());
}

fn recorded_request_count(transcript: &std::path::Path) -> usize {
    sent_messages(transcript).iter().filter(|message| matches!(message.kind, Kind::Request { .. })).count()
}

/// The params of each `initialize` lspcheck sent in `transcript`.
fn sent_initializes(transcript: &std::path::Path) -> Vec<Value> {
    sent_messages(transcript)
        .into_iter()
        .filter(|message| message.value["method"] == "initialize")
        .map(|message| message.value["params"].clone())
        .collect()
}

/// The messages lspcheck sent in `transcript`.
fn sent_messages(transcript: &std::path::Path) -> Vec<Message> {
    let text = std::fs::read_to_string(transcript).unwrap();
    let mut reader = FrameReader::default();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["dir"] == "out")
        .filter_map(|event| {
            event["data"]
                .as_str()
                .map(|s| s.as_bytes().to_vec())
                .or_else(|| event["data_base64"].as_str().and_then(lspcheck::transcript::base64_decode))
        })
        .flat_map(|bytes| reader.feed(&bytes))
        .filter_map(|chunk| match chunk {
            Chunk::Frame { body, .. } => Message::parse(&body).ok(),
            _ => None,
        })
        .collect()
}

/// Declares a test for each row, which calls `$check` with it. A row that
/// waits out timeouts then runs beside the others, instead of after them.
macro_rules! test_each {
    ($check:ident: $($(#[$attr:meta])* $test:ident($($row:expr),*);)*) => {
        $($(#[$attr])* #[test] fn $test() { $check($($row),*) })*
    };
}

fn fault(name: &str) -> Run {
    run(&["--fault", name], &[])
}

/// Runs a fault whose effect depends on where the server's reads happen to
/// end, until the stand-in says on stderr that it took effect. A stand-in
/// descheduled for the whole of a split write reads it in one piece, so the
/// fault can't act; that run says nothing either way and is repeated.
fn fault_taking_effect(name: &str, marker: &str) -> Run {
    run_taking_effect(&["--fault", name], marker)
}

/// Like [`fault_taking_effect`], for a stand-in started with `standin_args`.
fn run_taking_effect(standin_args: &[&str], marker: &str) -> Run {
    for _ in 0..5 {
        let r = run(standin_args, &[]);
        if r.server_stderr.contains(marker) {
            return r;
        }
    }
    panic!("the stand-in given {standin_args:?} never said {marker:?} in 5 runs");
}

fn expect(run: &Run, id: &str, verdict: &str) {
    assert_eq!(run.verdicts.get(id).map(String::as_str), Some(verdict), "{id}\n{}", run.stdout);
}

/// Every check except `failing` passes.
fn only_fails(run: &Run, failing: &[&str]) {
    let expected: Vec<(&str, &str)> = failing.iter().map(|id| (*id, "fail")).collect();
    passes_except(run, &expected);
}

/// What a check gets when a test expects nothing else of it: `pass`, but
/// `skip` for the mutation checks, since these runs don't mutate.
fn unremarkable(id: &str) -> &'static str {
    if MUTATION_CHECKS.contains(&id) { "skip" } else { "pass" }
}

const MUTATION_CHECKS: [&str; 3] = ["M1", "M2", "M3"];

/// Every check passes except those listed, which get the verdict given.
fn passes_except(run: &Run, expected: &[(&str, &str)]) {
    for (id, verdict) in &run.verdicts {
        let want = expected.iter().find(|(e, _)| e == id).map_or(unremarkable(id), |(_, v)| v);
        assert_eq!(verdict, want, "{id}\n{}", run.stdout);
    }
}

/// Like [`only_fails`], for a server that sends frames lspcheck can't read
/// (F1): such a frame might have been a response or message the correlation,
/// envelope and type checks judge, so J1, J2, J5, J7 and K2 are inconclusive.
fn only_fails_unread(run: &Run, failing: &[&str]) {
    only_fails_unread_with(run, failing, &["J1", "J2", "J5", "J7", "K2"]);
}

/// Like [`only_fails_unread`], for a frame lspcheck can't read that comes
/// before the answer to `initialize`: in the pre-initialize scenario it may
/// have been a reply to the notification L1 sends, so L1 is inconclusive too.
fn only_fails_unread_at_initialize(run: &Run, failing: &[&str]) {
    only_fails_unread_with(run, failing, &["J1", "J2", "J5", "J7", "K2", "L1"]);
}

fn only_fails_unread_with(run: &Run, failing: &[&str], inconclusive: &[&str]) {
    for (id, verdict) in &run.verdicts {
        let want = if failing.contains(&id.as_str()) {
            "fail"
        } else if inconclusive.contains(&id.as_str()) {
            "error"
        } else {
            unremarkable(id)
        };
        assert_eq!(verdict, want, "{id}\n{}", run.stdout);
    }
}

#[test]
fn the_clean_standin_passes_every_check() {
    let r = run(&[], &[]);
    only_fails(&r, &[]);
    expect(&r, "R1", "pass");
    expect(&r, "R3", "pass");
    expect(&r, "R2", "pass");
    expect(&r, "R4", "pass");
    for id in ["D1", "D3", "D5", "F1", "L6", "L7", "R4"] {
        assert!(result_row(&r, id).get("causes").is_none());
    }
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert_eq!(r.verdicts.len(), lspcheck::checks::CATALOGUE.len());
    // Without a profile, the report says so and the header doesn't mention one.
    assert_eq!(r.report["profile"], Value::Null);
    assert!(!r.stdout.lines().next().unwrap_or("").contains("profile"), "{}", r.stdout);
    // D1, D2 and D3 passed on evidence, not for lack of it.
    assert!(r.stdout.contains("informative position(s) on character boundaries"), "{}", r.stdout);
    assert!(
        r.stdout.contains("versioned diagnostics notification(s) named a version lspcheck had sent"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("informative position(s) on character boundaries after the change"), "{}", r.stdout);
    assert!(r.stdout.contains("textDocument/hover (hoverProvider) returned InvalidParams (-32602)"), "{}", r.stdout);
    assert!(r.stdout.contains("all 8 requests got responses with their exact ids"), "{}", r.stdout);
    assert!(r.stdout.contains("ParseError (-32700) response(s) with id null"), "{}", r.stdout);
    assert!(r.stdout.contains("following didOpen of a 4 MiB document"), "{}", r.stdout);
    // K1 passed on evidence: three positions for hover and highlights, one
    // selectionRange with all three, symbols, folding ranges and workspace symbols.
    assert!(
        r.stdout.contains("10 request(s) for 6 advertised method(s) were answered, none with MethodNotFound"),
        "{}",
        r.stdout
    );
    // D4 passed on evidence: the closed, the never-opened and the plain
    // request were all answered.
    assert!(r.stdout.contains("all three answered"), "{}", r.stdout);
    // K2 passed on evidence: results, the server's requests and its
    // diagnostics were validated.
    let k2 = &r.report["results"].as_array().unwrap().iter().find(|c| c["id"] == "K2").unwrap()["detail"];
    let counts: Vec<u64> = k2.as_str().unwrap().split(' ').filter_map(|w| w.parse().ok()).collect();
    assert!(counts.len() == 3 && counts.iter().all(|&n| n > 0), "{k2}");
    // D6 passed on evidence: the selectionRange replies were judged.
    assert!(
        r.stdout.contains("every range contains its position, and every parent contains its child"),
        "{}",
        r.stdout
    );
}

#[test]
fn junit_and_markdown_reports_agree_with_json() {
    let dir = tempfile::tempdir().unwrap();
    let json_path = dir.path().join("report.json");
    let junit_path = dir.path().join("report.xml");
    let markdown_path = dir.path().join("report.md");
    let mut cmd = Command::new(LSPCHECK);
    for (flag, value) in [("--timeout", "5"), ("--startup-timeout", "5"), ("--exit-timeout", "2")] {
        cmd.args([flag, value]);
    }
    cmd.arg("--json")
        .arg(&json_path)
        .arg("--junit")
        .arg(&junit_path)
        .arg("--markdown")
        .arg(&markdown_path)
        .arg("--transcripts")
        .arg(dir.path().join("t"))
        .arg("--")
        .arg(STANDIN)
        .args(["--fault", "shutdown-result"]);
    let out = output_with_watchdog(&mut cmd);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json: Value = serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
    let results = json["results"].as_array().unwrap();
    let verdict = |id: &str| results.iter().find(|r| r["id"] == id).unwrap()["verdict"].as_str().unwrap();
    assert_eq!(verdict("L4"), "fail");
    let problems: Vec<&Value> =
        results.iter().filter(|r| matches!(r["verdict"].as_str(), Some("fail" | "error"))).collect();
    assert_eq!(problems.len(), 1, "the fault fails exactly L4");
    assert_eq!(problems[0]["id"], "L4");

    // The XML carries one testcase per JSON result and the same verdict elements.
    let xml = std::fs::read_to_string(&junit_path).unwrap();
    assert_eq!(xml.matches("<testcase ").count(), results.len());
    assert_eq!(xml.matches("<failure ").count(), results.iter().filter(|r| r["verdict"] == "fail").count());
    assert_eq!(xml.matches("<error ").count(), results.iter().filter(|r| r["verdict"] == "error").count());
    assert_eq!(
        xml.matches("<skipped ").count(),
        results.iter().filter(|r| matches!(r["verdict"].as_str(), Some("skip" | "not-exercised"))).count()
    );
    assert!(xml.contains("<testsuites name=\"lspcheck\""), "{xml}");
    assert!(xml.contains("<failure type=\"MUST\" message="), "{xml}");
    assert!(
        xml.contains("name=\"L4 shutdown returns null (or an error) and the server keeps running until exit\""),
        "{xml}"
    );
    assert!(xml.trim_end().ends_with("</testsuites>"));

    // Every row carries its JSON verdict, and the failure comes first.
    let markdown = std::fs::read_to_string(&markdown_path).unwrap();
    let rows: Vec<&str> = markdown
        .lines()
        .skip_while(|line| !line.starts_with("| Verdict |"))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .collect();
    assert_eq!(rows.len(), results.len(), "{markdown}");
    assert!(rows[0].starts_with("| ❌ FAIL | [L4]("), "{markdown}");
    assert!(rows[0].contains("| MUST |"), "{markdown}");
    for r in results {
        let id = r["id"].as_str().unwrap();
        let cell = match r["verdict"].as_str().unwrap() {
            "fail" => "❌ FAIL",
            "error" => "⚠️ ERROR",
            "skip" => "⏭️ SKIP",
            "not-exercised" => "➖ N/E",
            _ => "✅ PASS",
        };
        let row =
            rows.iter().find(|line| line.contains(&format!("| [{id}]("))).unwrap_or_else(|| panic!("no {id} row"));
        assert!(row.starts_with(&format!("| {cell} | [{id}](")), "{row}");
    }
}

#[test]
fn aggregate_reports_reference_recorded_transcript_directory() {
    let dir = tempfile::tempdir().unwrap();
    let junit = dir.path().join("report.xml");
    let markdown = dir.path().join("report.md");
    let transcripts = dir.path().join("evidence");
    let r = run_command_in(
        &["--only", "F1", "--junit", junit.to_str().unwrap(), "--markdown", markdown.to_str().unwrap()],
        &[STANDIN, "--fault", "stdout-banner"],
        None,
        transcripts.clone(),
    );
    assert_eq!(r.status, 1, "{}", r.stdout);
    assert_eq!(r.verdicts.get("F1").map(String::as_str), Some("fail"));
    assert!(std::fs::read_dir(&transcripts).unwrap().next().is_some());
    assert!(r.stdout.contains(&format!("transcripts: {}\n", transcripts.display())), "{}", r.stdout);
    let xml = std::fs::read_to_string(junit).unwrap();
    assert!(xml.contains(&format!("\ntranscripts: {}</failure>", transcripts.display())), "{xml}");
    let text = std::fs::read_to_string(markdown).unwrap();
    assert!(text.contains(&format!("- F1: transcripts: `{}`\n", transcripts.display())), "{text}");
}

fn lawful_variation_fails_nothing(name: &str) {
    let r = if name == "slow-large-document" {
        run(&["--fault", name], &["--timeout", "1", "--startup-timeout", "10", "--large-document-mib", "2"])
    } else {
        fault(name)
    };
    if name == "wrong-params-other-code" {
        expect(&r, "R2", "pass");
        assert!(r.stdout.contains("not InvalidParams (which is preferred)"), "{}", r.stdout);
    }
    if name == "shutdown-exception" {
        assert!(
            r.stdout.contains("shutdown returned error -32603 (exception during shutdown), which LSP allows"),
            "{}",
            r.stdout
        );
    }
    if name == "capability-other-error" {
        assert!(r.stdout.contains("-32803 (RequestFailed) for textDocument/documentColor"), "{}", r.stdout);
    }
    if name == "slow-large-document" {
        expect(&r, "R3", "pass");
        assert!(r.server_stderr.contains("slow-large-document sleeping"), "{}", r.server_stderr);
        assert!(r.stdout.contains("following didOpen of a 2 MiB document"), "{}", r.stdout);
    }
    // With no versioned publish for the opened document, D2 has nothing
    // to judge and is not exercised instead of passing. A server that
    // takes no changes gives D3 none to judge, so it skips.
    let mut expected: Vec<(&str, &str)> = Vec::new();
    if matches!(name, "no-diagnostics" | "unversioned-diagnostics") {
        expected.push(("D2", "not-exercised"));
    }
    if name == "no-change-sync" {
        expected.push(("D3", "skip"));
    }
    if name == "no-diagnostics" {
        expected.push(("D5", "not-exercised"));
    }
    passes_except(&r, &expected);
    assert_eq!(r.status, 0, "{name}\n{}", r.stdout);
}

test_each! { lawful_variation_fails_nothing:
    lawful_extension_header("extension-header");
    lawful_decimal_ids("decimal-ids");
    lawful_long_header("long-header");
    lawful_answers_reordered("answers-reordered");
    lawful_slow_reads("slow-reads");
    lawful_big_dollar_reply("big-dollar-reply");
    lawful_newline_after_body("newline-after-body");
    // A cancelled request may get a result, -32800 or another error.
    lawful_defer_until_next("defer-until-next");
    lawful_cancelled_other_error("cancelled-other-error");
    lawful_utf8_encoding("utf8-encoding");
    lawful_past_line_end("past-line-end");
    lawful_grapheme_split("grapheme-split");
    lawful_foreign_locations("foreign-locations");
    lawful_positions_in_data("positions-in-data");
    lawful_no_diagnostics("no-diagnostics");
    lawful_unversioned_diagnostics("unversioned-diagnostics");
    lawful_full_sync("full-sync");
    lawful_stale_diagnostics("stale-diagnostics");
    lawful_stale_unversioned_diagnostics("stale-unversioned-diagnostics");
    lawful_no_change_sync("no-change-sync");
    // Not a registration of the sync notifications D3 depends on.
    lawful_register_other("register-other");
    lawful_unopened_error("unopened-error");
    lawful_closed_from_disk("closed-from-disk");
    lawful_disk_diagnostics_after_close("disk-diagnostics-after-close");
    lawful_empty_selection("empty-selection");
    lawful_reuse_answered_request_id("reuse-answered-request-id");
    lawful_await_progress_answer("await-progress-answer");
    lawful_wrong_params_other_code("wrong-params-other-code");
    lawful_trailing_fragment("trailing-fragment");
    lawful_silent_on_bad_json("silent-on-bad-json");
    lawful_bad_json_reply_at_shutdown("bad-json-reply-at-shutdown");
    lawful_slow_large_document("slow-large-document");
    lawful_capability_other_error("capability-other-error");
    lawful_echo_positions("echo-positions");
    lawful_extra_properties("extra-properties");
    lawful_custom_folding_range_kind("custom-folding-range-kind");
    lawful_unknown_kinds_and_tags("unknown-kinds-and-tags");
    lawful_shutdown_exception("shutdown-exception");
}

#[test]
fn a_hover_whose_contents_is_a_number_fails_k2() {
    let r = fault("hover-contents-number");
    only_fails(&r, &["K2"]);
    assert!(
        r.stdout.contains(
            "the result of textDocument/hover: result is {\"contents\":3}; required: Hover | null (closest: \
             result.contents is 3; required: MarkupContent | MarkedString | MarkedString[])"
        ),
        "{}",
        r.stdout
    );
}

#[test]
fn an_invalid_duplicate_hover_result_fails_k2() {
    for name in ["hover-invalid-second-result", "hover-invalid-result-after-error"] {
        let r = fault(name);
        only_fails(&r, &["J2", "K2"]);
        assert!(
            r.stdout.contains("the result of textDocument/hover: result is 3; required: Hover | null"),
            "{}",
            r.stdout
        );
    }
}

#[test]
fn a_workspace_symbol_without_a_name_fails_k2() {
    let r = fault("symbol-missing-name");
    only_fails(&r, &["K2"]);
    assert!(r.stdout.contains("the result of workspace/symbol: result is [{\"kind\":13,"), "{}", r.stdout);
    assert!(r.stdout.contains("required: SymbolInformation[] | WorkspaceSymbol[] | null"), "{}", r.stdout);
}

#[test]
fn a_log_message_of_a_type_lsp_doesnt_have_fails_k2() {
    let r = fault("bad-message-type");
    only_fails(&r, &["K2"]);
    assert!(
        r.stdout
            .contains("a window/logMessage notification: params.type is 9; required: MessageType: 1 | 2 | 3 | 4 | 5"),
        "{}",
        r.stdout
    );
}

#[test]
fn an_advertised_request_answered_with_method_not_found_fails_k1() {
    let r = fault("advertises-unimplemented");
    only_fails(&r, &["K1"]);
    assert!(
        r.stdout.contains("MethodNotFound (-32601) for 1 advertised request(s): textDocument/documentColor"),
        "{}",
        r.stdout
    );
}

#[test]
fn method_not_found_after_a_result_still_fails_k1() {
    // MethodNotFound seen for a K1 request is evidence even when a result for
    // the same id came first; the duplicate itself is J2's.
    let r = fault("method-not-found-after-result");
    only_fails(&r, &["K1", "J2"]);
    assert_eq!(result_row(&r, "K1")["causes"], serde_json::json!(["textDocument/documentColor"]));
    assert!(
        r.stdout.contains("MethodNotFound (-32601) for 1 advertised request(s): textDocument/documentColor"),
        "{}",
        r.stdout
    );
}

#[test]
fn a_skipped_frame_after_k1s_requests_leaves_k1_inconclusive() {
    // The MethodNotFound that follows the result is over the inspection
    // limit, so lspcheck skips it unread: it may have been the very
    // MethodNotFound that fails K1, so K1 can't pass.
    let r = run(&["--fault", "big-method-not-found-after-result"], &["--max-frame-mib", "1"]);
    expect(&r, "K1", "error");
    expect(&r, "F1", "error");
    assert!(r.stdout.contains("a MethodNotFound for one of K1's requests may have been in output"), "{}", r.stdout);
    // A frame skipped before initialize was answered, long before K1's
    // requests were sent, can't have held their replies.
    let r = run(&["--fault", "big-frame"], &["--max-frame-mib", "1", "--only", "K1,F1"]);
    expect(&r, "K1", "pass");
    expect(&r, "F1", "error");
}

/// The stand-in waits on `exit` until this test has opened its stdout, then
/// exits: the pipe stays open in a process lspcheck can't stop, so its final
/// drain of stdout ends at its deadline, not at the end of the stream.
#[cfg(target_os = "linux")]
#[test]
fn stdout_still_open_after_the_final_drain_leaves_k1_inconclusive() {
    let hold = tempfile::tempdir().unwrap();
    let dir = hold.path().to_path_buf();
    let holder = std::thread::spawn(move || {
        let deadline = Instant::now() + WATCHDOG;
        let pid = loop {
            if let Ok(pid) = std::fs::read_to_string(dir.join("pid")) {
                break pid;
            }
            assert!(Instant::now() < deadline, "the stand-in never asked for its stdout to be held");
            std::thread::sleep(Duration::from_millis(10));
        };
        let stdout = std::fs::OpenOptions::new().write(true).open(format!("/proc/{pid}/fd/1")).unwrap();
        std::fs::write(dir.join("held"), "").unwrap();
        stdout
    });
    let env = format!("LSPCHECK_STANDIN_HOLD={}", hold.path().display());
    // The exit wait outlasts the stand-in's own 30 s wait for the holder, so
    // lspcheck can't stop it before the holder has its stdout.
    let r = run_command(
        &["--only", "K1", "--exit-timeout", "40"],
        &["env", &env, STANDIN, "--fault", "stdout-held-on-exit"],
        None,
    );
    // Held until lspcheck had finished: whatever the pipe carried after the
    // drain's deadline, such as a MethodNotFound, lspcheck never read.
    drop(holder.join().unwrap());
    expect(&r, "K1", "error");
    assert!(
        detail(&r, "K1").starts_with(
            "inconclusive, because stdout stayed open after the server exited, so later output wasn't inspected: \
             a MethodNotFound for one of K1's requests"
        ),
        "{}",
        r.stdout
    );
}

#[test]
fn an_advertised_request_left_unanswered_leaves_k1_inconclusive() {
    // LSP sets no deadline for a response, so a request answered neither with
    // MethodNotFound nor anything else by the end of the session is ERROR.
    let r = fault("ignores-advertised");
    passes_except(&r, &[("K1", "error")]);
    assert!(result_row(&r, "K1").get("methods").is_none());
    assert!(
        r.stdout
            .contains("no response to textDocument/documentColor by the end of the session, so K1 couldn't judge it"),
        "{}",
        r.stdout
    );
}

#[test]
fn a_configuration_request_that_comes_with_k1s_last_reply_is_answered() {
    // A lawful server may hold what follows a request until its answer, and
    // this one asks for configuration with the reply to K1's last request.
    // lspcheck must answer it while it shuts the server down, or the half
    // written log notification is a false F1.
    let r = run(&["--fault", "config-before-log-finish"], &["--only", "K1,F1"]);
    passes_except(&r, &[]);
    expect(&r, "K1", "pass");
    expect(&r, "F1", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn a_held_reply_that_arrives_at_shutdown_still_answers_k1() {
    // A server that holds its workspace/symbol reply until the next input
    // answers it when `shutdown` arrives. With no document open, that is
    // K1's only request, and the reply read during `leave` still counts.
    let r = run(&["--fault", "no-open-close", "--fault", "defer-until-next"], &["--only", "K1"]);
    expect(&r, "K1", "pass");
    assert_eq!(result_row(&r, "K1")["methods"], serde_json::json!(["workspace/symbol"]));
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn k1_counts_replies_read_only_after_shutdown_finishes() {
    for (fault, verdict, status) in
        [("advertised-error-after-shutdown", "fail", 1), ("advertised-result-after-shutdown", "pass", 0)]
    {
        let (r, transcripts, _dir) = run_with_transcripts(&["--fault", fault], &["--only", "K1"]);
        expect(&r, "K1", verdict);
        let row = result_row(&r, "K1");
        assert!(row["methods"].as_array().unwrap().iter().any(|m| m == "textDocument/hover"));
        if verdict == "fail" {
            assert_eq!(row["causes"], serde_json::json!(["textDocument/hover"]));
        } else {
            assert!(row.get("causes").is_none());
        }
        assert_eq!(r.status, status, "{}", r.stdout);
        let events: Vec<Value> = std::fs::read_to_string(transcripts.join("capabilities.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let exited = events.iter().position(|e| e["event"] == "exited").unwrap();
        assert!(events[exited + 1..].iter().any(|e| e["dir"] == "in"), "{events:?}");
    }
}

#[test]
fn k1_sends_remaining_advertised_requests_after_a_timeout() {
    let r = run(
        &["--fault", "defer-hover-until-shutdown", "--fault", "advertises-unimplemented", "--fault", "echo-positions"],
        &["--only", "K1"],
    );
    expect(&r, "K1", "fail");
    assert_eq!(r.status, 1, "{}", r.stdout);
    assert!(
        r.stdout.contains("MethodNotFound (-32601) for 1 advertised request(s): textDocument/documentColor"),
        "{}",
        r.stdout
    );
    assert_eq!(hovers(&r, "lspcheck-k1.txt"), ["0:1", "1:5", "2:1"], "{}", r.server_stderr);
}

#[test]
fn k1_covers_all_requests_when_hover_waits_for_shutdown() {
    let r = run(&["--fault", "defer-hover-until-shutdown"], &["--only", "K1"]);
    expect(&r, "K1", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert!(r.stdout.contains("10 request(s) for 6 advertised method(s) were answered"), "{}", r.stdout);
}

#[test]
fn k1_names_every_unsent_request_after_an_unanswered_request_and_exit() {
    let r = run(&["--fault", "exit-on-first-hover", "--fault", "advertises-unimplemented"], &["--only", "K1"]);
    expect(&r, "K1", "error");
    assert_eq!(r.status, 2, "{}", r.stdout);
    let detail = r.stdout.replace("\n", " ").split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(detail.contains("no response to textDocument/hover at 1:2"), "{detail}");
    assert!(detail.contains("couldn't send textDocument/hover at 2:6 ("), "{detail}");
    assert!(detail.contains("the server exited with status 17"), "{detail}");
    let unsent = "not sent after that: textDocument/hover at 3:2, textDocument/documentHighlight at 1:2, \
                  textDocument/documentHighlight at 2:6, textDocument/documentHighlight at 3:2, \
                  textDocument/selectionRange";
    assert!(detail.contains(unsent), "{detail}");
    for label in
        ["textDocument/documentSymbol", "textDocument/foldingRange", "textDocument/documentColor", "workspace/symbol"]
    {
        assert!(detail.contains(&format!(", {label}")), "{label}: {detail}");
    }
    // The cause is given once, not repeated for each request left unsent.
    assert_eq!(detail.matches("exited with status 17").count(), 1, "{detail}");
}

/// The hover positions the stand-in reported for `file`, in order.
fn hovers(r: &Run, file: &str) -> Vec<String> {
    let prefix = format!("standin: hover at {file} ");
    r.server_stderr.lines().filter_map(|l| l.strip_prefix(&prefix)).map(str::to_string).collect()
}

#[test]
fn a_request_about_a_document_left_unanswered_leaves_k1_inconclusive() {
    // The documents scenario takes an unanswered request as no evidence, and
    // K1 can't judge a request with no response by the end of the session
    // either: it is an error, not a failure.
    let r = fault("drop-first-request");
    passes_except(&r, &[("K1", "error")]);
    assert!(r.stdout.contains("no response to textDocument/hover at 1:2 by the end of the session"), "{}", r.stdout);
}

#[test]
fn k1_asks_one_character_into_the_first_identifier_tokens_of_its_own_document() {
    let r = run(&["--fault", "echo-positions"], &["--only", "K1"]);
    expect(&r, "K1", "pass");
    assert_eq!(hovers(&r, "lspcheck-k1.txt"), ["0:1", "1:5", "2:1"], "{}", r.server_stderr);
}

#[test]
fn k1_asks_at_the_profiles_positions_in_the_negotiated_encoding() {
    // Column 3 of line 2 follows an emoji and a space: 3 UTF-16 code units in,
    // and 5 bytes.
    let (path, _keep) = profile(
        "[workspace]\nfiles = { \"src/main.txt\" = \"x\\n\u{1F600} target here\\n\" }\n\
         [document]\npath = \"src/main.txt\"\nlanguage_id = \"plaintext\"\npositions = [\"2:3\", \"1:2\"]\n",
    );
    for (faults, want) in
        [(&["echo-positions"][..], ["1:3", "0:1"]), (&["echo-positions", "utf8-encoding"], ["1:5", "0:1"])]
    {
        let args: Vec<&str> = faults.iter().flat_map(|f| ["--fault", f]).collect();
        let r = run(&args, &["--profile", path.to_str().unwrap(), "--only", "K1"]);
        expect(&r, "K1", "pass");
        assert_eq!(hovers(&r, "main.txt"), want, "{faults:?}\n{}", r.server_stderr);
        assert!(hovers(&r, "lspcheck-k1.txt").is_empty(), "{}", r.server_stderr);
    }
}

#[test]
fn a_bad_document_section_is_a_usage_error_before_any_server_starts() {
    let files = "[workspace]\nfiles = { \"main.go\" = \"package main\\n\" }\n";
    for (document, want) in [
        ("path = \"other.go\"\nlanguage_id = \"go\"\n", "document.path: \"other.go\" isn't a file"),
        ("path = \"main.go\"\nlanguage_id = \"go\"\npositions = [\"one:two\"]\n", "document.positions: \"one:two\""),
        ("path = \"main.go\"\nlanguage_id = \"go\"\npositions = [\"1:14\"]\n", "1:14 is past the end of line 1"),
        ("path = \"main.go\"\n", "document.language_id is required"),
    ] {
        let (path, keep) = profile(&format!("{files}[document]\n{document}"));
        let transcripts = keep.path().join("t");
        let out = Command::new(LSPCHECK)
            .args(["--profile", path.to_str().unwrap(), "--transcripts", transcripts.to_str().unwrap(), "--", STANDIN])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{document}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(want), "{document}: {stderr}");
        assert!(!transcripts.exists(), "nothing was set up for a run");
    }
}

#[test]
fn stdout_output_outside_frames_fails_f1_in_any_scenario() {
    let r = fault("stdout-banner");
    only_fails(&r, &["F1"]);
    assert_eq!(r.status, 1, "F1 is a MUST check");
    assert!(r.stdout.contains("standin starting"), "{}", r.stdout);
    assert_eq!(result_row(&r, "F1")["causes"], serde_json::json!(["stray-bytes"]));
    // Only the pre-initialize scenario sees this one.
    let r = fault("preinit-banner");
    only_fails(&r, &["F1"]);
    assert!(r.stdout.contains("in pre-initialize"), "{}", r.stdout);
}

#[test]
fn a_control_byte_in_a_header_fails_f1() {
    only_fails_unread_at_initialize(&fault("nul-header"), &["F1"]);
}

#[test]
fn a_content_type_that_isnt_a_media_type_fails_f1() {
    only_fails_unread_at_initialize(&fault("bad-content-type"), &["F1"]);
}

#[test]
fn output_written_just_before_exit_is_still_judged() {
    // The bad line follows 100,000 frames that are still queued when the
    // server exits; F1 must see it.
    // The server writes it all after exit arrives, and a slow runner may take
    // a while to read it, so the exit allowance is generous.
    let r = run(&["--fault", "exit-flood"], &["--exit-timeout", "30"]);
    expect(&r, "F1", "fail");
    assert!(r.stdout.contains("goodbye"), "{}", r.stdout);
}

#[test]
fn a_failure_seen_directly_stands_when_other_frames_were_skipped() {
    // shutdown's wrong result was read; a skipped frame elsewhere can't explain it.
    let r = run(&["--fault", "shutdown-result", "--fault", "big-frame"], &["--max-frame-mib", "1"]);
    expect(&r, "L4", "fail");
    expect(&r, "F1", "error");
    assert_eq!(r.status, 1, "{}", r.stdout);
}

#[test]
fn a_frame_skipped_after_a_missed_reply_doesnt_excuse_it() {
    // The $/ request goes unanswered; the oversized frame comes only on exit,
    // long after lspcheck stopped waiting, so it can't have held the reply.
    let r = run(&["--fault", "ignore-dollar-request", "--fault", "big-frame-on-exit"], &["--max-frame-mib", "1"]);
    expect(&r, "J4", "fail");
    expect(&r, "F1", "error");
}

#[test]
fn a_frame_skipped_before_a_request_was_sent_doesnt_excuse_its_missing_reply() {
    // The oversized frame comes before the reply to initialize, long before
    // J4's and J6's requests are sent, so it can't have held their replies.
    // The checks judged across the whole stream are still inconclusive.
    for (f, id) in [("ignore-dollar-request", "J4"), ("drop-concurrent", "J6")] {
        let r = run(&["--fault", "big-frame", "--fault", f], &["--max-frame-mib", "1"]);
        expect(&r, id, "fail");
        expect(&r, "F1", "error");
    }
    // Skipped while J4's first request was answered, before the $/ request
    // that goes unanswered was sent.
    let r = run(
        &["--fault", "big-frame-before-unknown-reply", "--fault", "ignore-dollar-request"],
        &["--max-frame-mib", "1", "--only", "J4"],
    );
    expect(&r, "J4", "fail");
}

#[test]
fn a_frame_unfinished_while_lspcheck_waited_makes_its_absence_inconclusive() {
    // A frame begun just before the shutdown reply swallows it, and is only
    // found to be cut short when the stream ends, after lspcheck stopped
    // waiting. The reply may have been in it, so L4 can't fail.
    let r = run(&["--fault", "inflated-before-shutdown"], &["--timeout", "2"]);
    expect(&r, "F1", "fail");
    for (id, v) in &r.verdicts {
        if id != "F1" {
            assert_ne!(v, "fail", "{id}\n{}", r.stdout);
        }
    }
    expect(&r, "L4", "error");
    assert!(r.stdout.contains("inconclusive, because some of the server's frames couldn't be read"), "{}", r.stdout);
}

#[test]
fn a_frame_unfinished_when_inspection_stops_makes_its_absence_inconclusive() {
    // J4's $/ reply is swallowed by a frame that never ends; at shutdown,
    // after J4 was judged, the server writes past the output budget, so
    // lspcheck stops inspecting inside that frame. It may have held the reply.
    let r = run(&["--fault", "inflated-on-dollar-request", "--fault", "flood-on-shutdown"], &["--max-output-mib", "1"]);
    expect(&r, "J4", "error");
    assert!(result_row(&r, "J4").get("causes").is_none());
    assert!(r.stdout.contains("a frame was still unfinished when lspcheck stopped inspecting"), "{}", r.stdout);
    assert!(!r.verdicts.values().any(|v| v == "fail"), "{}", r.stdout);
}

#[test]
fn a_cancelled_answer_swallowed_by_an_unfinished_frame_is_inconclusive() {
    // The answer to the cancelled request goes inside a frame found cut short
    // only when the stream ends, after C1 was judged. The stream ends because
    // lspcheck stops the server, so the rest of the frame might have come.
    let r = fault("inflated-on-cancel");
    expect(&r, "C1", "error");
    expect(&r, "F1", "error");
    assert!(!r.verdicts.values().any(|v| v == "fail"), "{}", r.stdout);
}

#[test]
fn a_frame_cut_short_by_lspchecks_own_cleanup_doesnt_fail_f1() {
    // The shutdown reply is half written when lspcheck's wait for it runs
    // out; the stand-in stays running, so cleanup signals it and the stream
    // ends inside the reply. lspcheck cut the frame itself, and a too-large
    // Content-Length would look the same, so F1 is inconclusive.
    let (r, t, _keep) = run_with_transcripts(&["--fault", "half-written-shutdown-reply"], &["--timeout", "1"]);
    expect(&r, "F1", "error");
    assert!(
        r.stdout.contains("lspcheck saw stdout end inside a frame after it began stopping the server's processes"),
        "{}",
        r.stdout
    );
    assert!(!r.verdicts.values().any(|v| v == "fail"), "{}", r.stdout);
    // The transcript still shows the frame cut short, after the stop began.
    let events: Vec<Value> = std::fs::read_to_string(t.join("lifecycle.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let stopping = events.iter().position(|e| e["note"] == "lspcheck is stopping the server").expect("stopping note");
    let truncated = events.iter().position(|e| e["kind"] == "truncated").expect("truncated entry");
    assert!(stopping < truncated, "{events:?}");
}

#[test]
fn a_header_section_cut_short_by_lspchecks_own_cleanup_doesnt_fail_f1() {
    // As above, but the stand-in stops after the header section's first
    // line, before the blank line that ends it.
    let r = run(&["--fault", "half-written-shutdown-header"], &["--timeout", "1"]);
    expect(&r, "F1", "error");
    assert!(
        r.stdout.contains("lspcheck saw stdout end inside a frame after it began stopping the server's processes"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains(" bytes of its header section came"), "{}", r.stdout);
    assert!(!r.verdicts.values().any(|v| v == "fail"), "{}", r.stdout);
}

#[test]
fn a_header_section_the_server_cuts_short_itself_fails_f1() {
    // The server writes a header section's first line and exits on its own,
    // before lspcheck signals it.
    let r = fault("half-header-on-exit");
    expect(&r, "F1", "fail");
    assert_eq!(result_row(&r, "F1")["causes"], serde_json::json!(["bad-header"]));
    assert!(r.stdout.contains("the stream ended inside a header section"), "{}", r.stdout);
    for (id, v) in &r.verdicts {
        if id != "F1" {
            assert_ne!(v, "fail", "{id}\n{}", r.stdout);
        }
    }
}

#[test]
fn a_header_section_the_server_ends_its_stream_after_loses_no_output() {
    // The server writes a whole header section and exits before any of its
    // body. F1 fails on that frame, and the checks that judge every frame are
    // inconclusive about it, as about any frame F1 fails. But a message would
    // have been in the body, so the checks that ask only whether lspcheck
    // missed output since a request (K1, J3) pass.
    let r = fault("header-only-on-exit");
    only_fails_unread(&r, &["F1"]);
    assert_eq!(result_row(&r, "F1")["causes"], serde_json::json!(["truncated-body"]));
    assert!(r.stdout.contains("stream ended 0 bytes into a 52-byte body"), "{}", r.stdout);
}

/// The server exits by itself, but a child it left behind is still writing
/// a frame to the same stdout when lspcheck stops it.
#[test]
fn a_frame_cut_short_by_stopping_a_leftover_doesnt_fail_f1() {
    let r = fault("half-frame-in-leftover");
    expect(&r, "F1", "error");
    assert!(result_row(&r, "F1").get("causes").is_none());
    assert!(r.stdout.contains("so it may have cut the frame short: 17 of 52 body bytes came"), "{}", r.stdout);
    expect(&r, "L9", "fail");
    for (id, v) in &r.verdicts {
        if id != "L9" {
            assert_ne!(v, "fail", "{id}\n{}", r.stdout);
        }
    }
}

/// The fault `f` starts a frame that never ends, inside the window the checks
/// `ids` judge, while they are still judged as passing or not exercised. The
/// frame is found cut short only when the stream ends; it may have held what
/// they look for.
/// F1 fails where the server itself ends a stream inside the frame, and is
/// inconclusive where every such stream ends because lspcheck stops it.
fn verdicts_before_a_cut_short_frame_are_inconclusive(f: &str, ids: &[&str], f1: &str) {
    let r = run(&["--fault", f], &["--timeout", "2"]);
    for id in ids {
        expect(&r, id, "error");
    }
    assert!(
        r.stdout.contains("inconclusive, because some of the server's frames couldn't be read"),
        "{f}\n{}",
        r.stdout
    );
    expect(&r, "F1", f1);
    for (id, v) in &r.verdicts {
        if id != "F1" {
            assert_ne!(v, "fail", "{f}: {id}\n{}", r.stdout);
        }
    }
}

test_each! { verdicts_before_a_cut_short_frame_are_inconclusive:
    // The frame starts at shutdown, before the cancellation scenario's window
    // ends; it may have held a second answer for C1.
    cancellation_verdicts_before_a_cut_short_frame("inflated-before-shutdown", &["C1", "C2", "C3"], "fail");
    // The frame starts at the change, while document A is open.
    document_verdicts_before_a_cut_short_frame("inflated-on-change", &["D1", "D2", "D3", "D5", "D6"], "error");
    // The frame swallows the framing scenario's plain request, which would
    // have left the variants not exercised.
    framing_verdicts_before_a_cut_short_frame("inflated-on-first-probe", &["F3", "F4", "F5", "F6", "F7"], "error");
}

#[test]
fn a_reply_skipped_while_lspcheck_waited_makes_its_absence_inconclusive() {
    // The $/ request's reply is over the inspection limit, so lspcheck never
    // sees it: J4 can't say it went unanswered. Within the limit it passes.
    let r = run(&["--fault", "big-dollar-reply"], &["--max-frame-mib", "1", "--only", "J4"]);
    expect(&r, "J4", "error");
    assert!(r.stdout.contains("inconclusive"), "{}", r.stdout);
    expect(&run(&["--fault", "big-dollar-reply"], &["--only", "J4"]), "J4", "pass");
}

#[test]
fn requests_lspcheck_couldnt_send_are_errors_not_failures() {
    // The server stops reading while lspcheck answers its request, so
    // lspcheck can't deliver the requests J4 and L4 depend on.
    // Only run the three scenarios asserted below: waiting on this blocked
    // server in every scenario can exceed the watchdog on Windows. L2 isn't
    // selected, since it runs every scenario.
    let r = run(&["--fault", "block-after-init"], &["--timeout", "1", "--only", "J4,L4,L6,F3,F4,F5,F6,F7,L7"]);
    for id in ["J4", "L4", "L6"] {
        expect(&r, id, "error");
    }
    // So can the plain request the framing checks start with, which can't
    // then tell whether the server answers requests.
    for id in ["F3", "F4", "F5", "F6", "F7"] {
        expect(&r, id, "error");
    }
    // exit reached its pipe there, but lspcheck hadn't finished answering the
    // configuration request, read before then, by the exit deadline: the
    // server may be waiting for that answer.
    expect(&r, "L7", "error");
    assert!(detail(&r, "L7").contains("workspace/configuration request \"cfg\""), "{}", r.stdout);
    assert_eq!(r.status, 2, "no MUST failure\n{}", r.stdout);
}

#[test]
fn a_content_length_counted_in_characters_fails_f2() {
    let r = fault("char-length");
    // The frame can't be read either, so F1 fails too.
    only_fails_unread_with(&r, &["F1", "F2"], &["J1", "J2", "J3", "J5", "J7", "K2", "R4"]);
    assert!(r.stdout.contains("counts characters, but"), "{}", r.stdout);
}

/// Also with whitespace after the JSON, or an extension header before the next
/// frame's Content-Length.
fn a_character_count_beside_another_fault_fails_f2(other: &str) {
    let r = run(&["--fault", "char-length", "--fault", other], &[]);
    expect(&r, "F2", "fail");
    assert!(r.stdout.contains("counts characters, but"), "{other}\n{}", r.stdout);
}

test_each! { a_character_count_beside_another_fault_fails_f2:
    a_character_count_with_a_newline_after_the_body_fails_f2("newline-after-body");
    a_character_count_with_an_extension_header_fails_f2("extension-header");
    a_character_count_with_a_long_header_fails_f2("long-header");
}

#[test]
fn deep_json_preserves_framing_but_leaves_message_checks_inconclusive() {
    // Only the deep notification has non-ASCII bytes. It establishes F2,
    // and J4's replies after it still count. The checks that need to know
    // what the notification held can't pass.
    let r = run(&["--fault", "deep-json-before-unknown-reply", "--fault", "ascii-escape"], &[]);
    only_fails_unread_with(&r, &[], &["J1", "J2", "J3", "J5", "J7", "K2"]);
    assert_eq!(r.status, 2, "{}", r.stdout);
    for id in ["J3", "J5"] {
        assert!(detail(&r, id).contains("recursion limit"), "{}", r.stdout);
    }
}

#[test]
fn a_correctly_counted_body_that_isnt_json_fails_f1_not_f2() {
    let r = fault("trailing-junk");
    only_fails_unread_at_initialize(&r, &["F1"]);
}

#[test]
fn a_body_the_next_header_line_would_complete_fails_f1_not_f2() {
    // Joined to the next frame's first header line, the body would be JSON,
    // but the next header section starts where the body was declared to end.
    only_fails_unread_at_initialize(&fault("json-into-next-header"), &["F1"]);
    // Even when that header line isn't valid.
    only_fails_unread_at_initialize(&fault("json-into-bad-header"), &["F1"]);
}

#[test]
fn wrong_lengths_that_count_neither_characters_nor_code_units_fail_f1_not_f2() {
    // Content-Length 1 for a long body, and one 10,000 bytes too long on the last frame.
    for name in ["long-miscount", "overlong-last-frame"] {
        let r = fault(name);
        expect(&r, "F1", "fail");
        expect(&r, "F2", "pass");
    }
}

#[test]
fn every_unreadable_body_is_examined_for_f2() {
    // 70 unreadable bodies come before the miscounted ones in each scenario.
    let r = run(&["--fault", "bad-bodies", "--fault", "char-length"], &[]);
    expect(&r, "F2", "fail");
}

#[test]
fn escaped_non_ascii_output_leaves_f2_not_exercised() {
    let r = fault("ascii-escape");
    expect(&r, "F2", "not-exercised");
    for (id, v) in &r.verdicts {
        if id != "F2" {
            assert_eq!(v, unremarkable(id), "{id}\n{}", r.stdout);
        }
    }
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn a_server_lost_on_the_f2_probe_doesnt_fail_what_follows() {
    // The probe for F2's evidence has a string id, and this server exits on
    // it. F3's last part comes after it, and isn't run. The same exit leaves
    // concurrent and odd string-id requests unanswered, so J6 and R4 fail.
    let r = fault("exit-on-string-id");
    expect(&r, "F2", "not-exercised");
    expect(&r, "F3", "pass");
    expect(&r, "J1", "not-exercised");
    expect(&r, "J6", "fail");
    expect(&r, "R4", "fail");
    // Only the first string id was delivered before the server exited.
    assert_eq!(result_row(&r, "R4")["causes"], serde_json::json!(["empty-string"]));
    assert!(r.stdout.contains("the part that splits multibyte characters wasn't run"), "{}", r.stdout);
    assert!(r.stdout.contains("the server exited with status 2"), "{}", r.stdout);
    assert!(r.verdicts.iter().all(|(id, v)| v != "fail" || matches!(id.as_str(), "J6" | "R4")), "{}", r.stdout);
}

#[test]
fn input_split_across_writes_must_be_read() {
    // A reader that expects each header section in one read.
    only_fails(&fault_taking_effect("split-header", "split-header dropped"), &["F3"]);
    // A reader that decodes each read on its own, so a character cut in two is mangled.
    let r = fault_taking_effect("split-utf8", "split-utf8 mangled");
    only_fails(&r, &["F3"]);
    assert!(r.stdout.contains("cut inside them"), "{}", r.stdout);
}

#[test]
fn frames_coalesced_in_one_write_must_all_be_read() {
    // Where the server's reads end decides whether the fault can act, so
    // repeat until it says it did.
    let r = fault_taking_effect("first-frame-per-read", "first-frame-per-read dropped");
    only_fails(&r, &["F4"]);
    assert!(r.stdout.contains("1 of 2 requests went unanswered"), "{}", r.stdout);
    // Even when slow reads make the server read each frame separately, the
    // fault must act on F4's shape only: `initialized` coalescing with J6's
    // requests isn't a read of three frames with $/setTrace in it.
    let r = run_taking_effect(
        &["--fault", "first-frame-per-read", "--fault", "slow-reads"],
        "first-frame-per-read dropped",
    );
    only_fails(&r, &["F4"]);
}

#[test]
fn counting_incoming_characters_instead_of_bytes_fails_f5() {
    let r = fault("char-length-input");
    expect(&r, "F5", "fail");
    // The probe with non-ASCII output for F2 isn't sent to a server that can't read it.
    // Nor can it read D1's document, whose emoji put its input out of step:
    // no position or versioned diagnostics come back, which says nothing
    // about how it counts them. It had stopped answering before D4's
    // requests, so their going unanswered says nothing about documents that
    // aren't open: D4 is an error. R4 also fails because this request includes
    // a valid non-ASCII string id that the server can't parse.
    passes_except(
        &r,
        &[
            ("F5", "fail"),
            ("R4", "fail"),
            ("F2", "not-exercised"),
            ("D1", "not-exercised"),
            ("D2", "not-exercised"),
            ("D3", "not-exercised"),
            ("D4", "error"),
            ("D5", "not-exercised"),
            ("D6", "not-exercised"),
        ],
    );
    assert!(r.stdout.contains("but the server had already stopped answering"), "{}", r.stdout);
    // F3's multibyte part depends on F5, and says it wasn't run.
    assert!(r.stdout.contains("wasn't run, because F5 didn't pass"), "{}", r.stdout);
}

#[test]
fn rejecting_a_client_content_type_fails_f6_and_f7() {
    only_fails(&fault("no-content-type"), &["F6", "F7"]);
    let r = fault("strict-charset");
    only_fails(&r, &["F7"]);
    assert_eq!(r.status, 0, "F7 is a SHOULD check");
}

#[test]
fn variants_after_the_server_stops_answering_are_inconclusive() {
    // The server exits at F6; F7, sent to the same server after it, can't be
    // judged. F3 to F5 have a server of their own and are still decided.
    let r = run(&["--fault", "exit-on-content-type"], &["--only", "F3,F4,F5,F6,F7"]);
    for id in ["F4", "F3", "F5"] {
        expect(&r, id, "pass");
    }
    expect(&r, "F6", "fail");
    expect(&r, "F7", "error");
    assert!(r.stdout.contains("the server exited after F6 didn't pass"), "{}", r.stdout);
}

#[test]
fn exiting_on_the_legacy_charset_fails_only_f7() {
    // terraform-ls 0.39.1 exits on the legacy spelling. F6 and F7 have a
    // server of their own, so the framing variants are still decided.
    let r = fault("exit-on-legacy-charset");
    only_fails(&r, &["F7"]);
    assert_eq!(r.status, 0, "F7 is a SHOULD check");
}

#[test]
fn framing_variants_are_not_exercised_when_plain_requests_go_unanswered() {
    let r = run(&["--fault", "ignore-unknown-requests"], &["--timeout", "2", "--only", "J4,F3,F4,F5,F6,F7"]);
    expect(&r, "J4", "fail");
    for id in ["F3", "F4", "F5", "F6", "F7"] {
        expect(&r, id, "not-exercised");
    }
}

#[test]
fn a_non_utf8_charset_fails_f8() {
    let r = fault("latin1");
    only_fails(&r, &["F8"]);
    assert_eq!(r.status, 0, "F8 is a SHOULD check");
}

#[test]
fn answering_before_initialize_fails_l1() {
    let r = fault("no-pre-init-error");
    only_fails(&r, &["L1"]);
    assert_eq!(result_row(&r, "L1")["causes"], serde_json::json!(["wrong-response"]));
    assert_eq!(r.status, 0, "L1 is a SHOULD check");
}

#[test]
fn an_error_before_initialize_without_a_message_fails_l1() {
    // ServerNotInitialized without the string `message` it needs is neither
    // the error L1 expects nor well formed, so L1 fails rather than matching
    // the code. J5 fails the envelope too.
    let r = fault("pre-init-error-no-message");
    only_fails(&r, &["J5", "L1"]);
    assert_eq!(result_row(&r, "L1")["causes"], serde_json::json!(["wrong-response"]));
    assert!(r.stdout.contains("an error whose message isn't a string"), "{}", r.stdout);
    assert!(r.stdout.contains("instead of ServerNotInitialized"), "{}", r.stdout);
}

#[test]
fn l1_records_a_notification_reply_beside_each_proven_request_failure() {
    for (fault, causes) in [
        ("no-pre-init-error", &["notification-reply", "wrong-response"][..]),
        ("ignore-pre-init-requests", &["notification-reply", "unanswered"]),
        // Only the request's answer exceeds the limit. Skipping it leaves
        // the observed notification reply as the sole established cause.
        ("big-pre-init-error", &["notification-reply"]),
    ] {
        let r = run(
            &["--fault", "reply-to-pre-init-notification", "--fault", fault],
            &["--only", "L1", "--max-frame-mib", "1", "--timeout", "2"],
        );
        expect(&r, "L1", "fail");
        assert_eq!(result_row(&r, "L1")["causes"], serde_json::json!(causes), "{fault}\n{}", r.stdout);
    }
}

#[test]
fn output_skipped_after_a_missed_answer_doesnt_excuse_it() {
    // The request before initialize goes unanswered; the frame too big to
    // inspect comes only with the answer to initialize, after lspcheck
    // stopped waiting, so it can't have held the answer.
    let r = run(
        &["--fault", "ignore-pre-init-requests", "--fault", "big-frame"],
        &["--timeout", "2", "--max-frame-mib", "1", "--only", "L1"],
    );
    expect(&r, "L1", "fail");
    assert_eq!(result_row(&r, "L1")["causes"], serde_json::json!(["unanswered"]));
}

#[test]
fn strict_turns_should_failures_into_status_1() {
    // L4 passes beside the failure.
    assert_eq!(run(&["--fault", "no-pre-init-error"], &["--strict", "--only", "L1,L4"]).status, 1);
}

#[test]
fn bad_initialize_results_fail_l2() {
    // D1 can't count positions in an encoding lspcheck didn't offer, and D2
    // and D3 can't judge without it either; without capabilities the server
    // doesn't ask for didOpen, so all three are skipped, and it advertises no
    // document request, so D4 skips too. D6 can't clamp in the bad encoding,
    // and skips with no capabilities. K1 can't count its positions in the
    // bad encoding either, and has no capabilities to read without them. An
    // initialize result without capabilities isn't an InitializeResult, so
    // K2 fails it too.
    passes_except(
        &fault("bad-encoding"),
        &[
            ("L2", "fail"),
            ("D1", "error"),
            ("D2", "error"),
            ("D3", "error"),
            ("D5", "error"),
            ("D6", "error"),
            ("K1", "error"),
        ],
    );
    passes_except(
        &fault("no-capabilities"),
        &[
            ("L2", "fail"),
            ("D1", "skip"),
            ("D2", "skip"),
            ("D3", "skip"),
            ("D4", "skip"),
            ("D5", "skip"),
            ("D6", "skip"),
            ("R2", "not-exercised"),
            ("K1", "not-exercised"),
            ("K2", "fail"),
        ],
    );
}

#[test]
fn l2_judges_the_initialize_result_even_if_initialized_cant_be_sent() {
    let r = run(&["--fault", "close-stdin-before-initialize-reply"], &["--only", "L2,J4,L4,L6"]);
    expect(&r, "L2", "pass");
    for id in ["J4", "L4", "L6"] {
        expect(&r, id, "error");
    }
    assert!(r.stdout.contains("not judged: couldn't send initialized"), "{}", r.stdout);
    let r = run(&["--fault", "close-stdin-before-initialize-reply", "--fault", "no-capabilities"], &["--only", "L2"]);
    expect(&r, "L2", "fail");
    assert!(r.stdout.contains("the result has no capabilities"), "{}", r.stdout);
}

#[test]
fn a_refused_initialize_is_an_error_not_a_failure() {
    let r = fault("init-error");
    expect(&r, "L2", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    assert_eq!(r.status, 2);
    assert!(r.stdout.contains("Required SDK is unavailable"), "{}", r.stdout);
}

#[test]
fn replies_sent_before_their_requests_dont_count() {
    only_fails(&fault("early-replies"), &["J2", "J4"]);
}

#[test]
fn wrong_unknown_method_errors_fail_j4() {
    let both = fault("wrong-unknown-error");
    only_fails(&both, &["J4"]);
    assert_eq!(result_row(&both, "J4")["causes"], serde_json::json!(["dollar:wrong-response", "plain:wrong-response"]));
    let dollar = fault("ignore-dollar-request");
    only_fails(&dollar, &["J4"]);
    assert_eq!(result_row(&dollar, "J4")["causes"], serde_json::json!(["dollar:unanswered"]));
}

#[test]
fn j4_does_not_blame_a_skipped_reply_beside_a_wrong_one() {
    // The first request gets a wrong answer. Only a fully inspected wait
    // can also establish that the second request went unanswered.
    for (fault, causes) in [
        ("big-dollar-reply", serde_json::json!(["plain:wrong-response"])),
        ("ignore-dollar-request", serde_json::json!(["dollar:unanswered", "plain:wrong-response"])),
    ] {
        let r = run(
            &["--fault", "wrong-unknown-error", "--fault", fault],
            &["--only", "J4", "--max-frame-mib", "1", "--timeout", "2"],
        );
        expect(&r, "J4", "fail");
        assert_eq!(result_row(&r, "J4")["causes"], causes, "{}", r.stdout);
    }
}

#[test]
fn an_unanswered_request_that_couldnt_be_delivered_after_it_still_fails_j4() {
    // The server exits on the first unknown request: it goes unanswered, and
    // the second can't be written. The failure seen stands rather than
    // becoming an error because lspcheck couldn't send the second.
    let r = run(&["--fault", "exit-on-unknown-request"], &["--only", "J4"]);
    expect(&r, "J4", "fail");
    assert_eq!(result_row(&r, "J4")["causes"], serde_json::json!(["plain:unanswered"]));
    assert!(r.stdout.contains("the server closed its stdout without responding"), "{}", r.stdout);
    assert!(r.stdout.contains("the server's stdin is closed"), "{}", r.stdout);
}

#[test]
fn j4_names_only_the_waits_it_read_in_full() {
    // Both unknown requests go unanswered, but an oversized frame arrives
    // during one wait only. That wait could have hidden a reply, so J4 names
    // the other as unanswered and says the first may have been answered
    // unseen, rather than calling the failure inconclusive.
    for (name, unseen, read, cause) in [
        (
            "big-frame-on-first-unknown-request",
            "lspcheck/unknownRequest",
            "$/lspcheck/unknownRequest",
            "dollar:unanswered",
        ),
        (
            "big-frame-on-dollar-unknown-request",
            "$/lspcheck/unknownRequest",
            "lspcheck/unknownRequest",
            "plain:unanswered",
        ),
    ] {
        let r = run(&["--fault", name], &["--only", "J4", "--max-frame-mib", "1"]);
        expect(&r, "J4", "fail");
        assert_eq!(result_row(&r, "J4")["causes"], serde_json::json!([cause]));
        assert!(
            r.stdout.contains(&format!(
                "no response came to request {read}; request {unseen} may have been answered unseen"
            )),
            "{name}\n{}",
            r.stdout
        );
        assert!(!r.stdout.contains("inconclusive"), "{name}\n{}", r.stdout);
    }
}

#[test]
fn method_not_found_without_a_message_fails_j4() {
    let r = run(&["--fault", "unknown-request-error-no-message"], &["--only", "J4,J5"]);
    expect(&r, "J4", "fail");
    expect(&r, "J5", "fail");
    assert!(r.stdout.contains("an error whose message isn't a string"), "{}", r.stdout);
    assert!(r.stdout.contains("instead of MethodNotFound"), "{}", r.stdout);
}

#[test]
fn a_string_id_answered_as_a_number_fails_j1() {
    let r = fault("string-id-to-number");
    // The concurrent request whose id was changed never gets a reply with its
    // own id, so J6 fails too; R4 also checks the numeric-looking string id.
    only_fails(&r, &["J1", "J6", "R4"]);
    expect(&r, "R4", "fail");
    assert_eq!(result_row(&r, "R4")["causes"], serde_json::json!(["numeric-string"]));
    assert!(r.stdout.contains("where lspcheck sent"), "{}", r.stdout);
}

#[test]
fn mangled_odd_string_ids_fail_r4() {
    let r = fault("mangles-odd-ids");
    expect(&r, "R4", "fail");
    assert!(
        r.verdicts.iter().all(|(id, verdict)| { verdict != "fail" || matches!(id.as_str(), "R4" | "J1" | "J2") }),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("likely id mangling"), "{}", r.stdout);
}

#[test]
fn negative_integer_ids_must_get_a_response() {
    let r = fault("drops-negative-ids");
    only_fails(&r, &["R4"]);
    expect(&r, "R4", "fail");
    assert!(r.stdout.contains("-1"), "{}", r.stdout);
}

#[test]
fn an_odd_id_answered_with_neither_result_nor_error_fails_r4() {
    // The message carries id 0 but answers nothing (and is malformed, J5).
    let r = fault("no-outcome-for-id-zero");
    only_fails(&r, &["R4", "J5"]);
    let r4 = detail(&r, "R4");
    assert!(r4.starts_with("delivered request id(s) 0 got no response with the exact id"), "{r4}");
    assert!(r4.contains("id(s) 0 got only a message with the id but no well-formed"), "{r4}");
    // An "error" that isn't an object is no outcome either.
    let r = fault("null-error-for-id-zero");
    only_fails(&r, &["R4", "J5"]);
    assert!(detail(&r, "R4").starts_with("delivered request id(s) 0 got no response"), "{}", r.stdout);
}

#[test]
fn an_answer_after_a_message_with_only_the_id_satisfies_r4() {
    // The first message carries id 0 but no outcome (J5), and the answer
    // after it is a second response to the request (J2). R4 waits past the
    // first for the answer.
    let r = fault("no-outcome-then-answer-id-zero");
    only_fails(&r, &["J2", "J5"]);
    // When another id goes unanswered, the answer to id 0, which carries it
    // exactly, isn't taken for a mangled id.
    let r = run(&["--fault", "no-outcome-then-answer-id-zero", "--fault", "drops-negative-ids"], &["--only", "R4"]);
    expect(&r, "R4", "fail");
    let r4 = detail(&r, "R4");
    assert!(r4.starts_with("delivered request id(s) -1, -2147483648 got no response"), "{r4}");
    assert!(!r4.contains("mangling"), "{r4}");
}

#[test]
fn a_reply_read_before_its_request_was_sent_doesnt_satisfy_r4() {
    // The reply for -1 comes with the answer to 0, before lspcheck sends -1,
    // and -1 itself gets only a message with its id (J5). The early reply
    // answers nothing lspcheck had sent (J2).
    let r = fault("early-reply-for-id-minus-one");
    only_fails(&r, &["R4", "J2", "J5"]);
    let j2 = r.report["results"].as_array().unwrap().iter().find(|row| row["id"] == "J2").unwrap();
    assert_eq!(j2["causes"], serde_json::json!(["early-reply"]));
    let r4 = detail(&r, "R4");
    assert!(r4.starts_with("delivered request id(s) -1 got no response with the exact id"), "{r4}");
}

#[test]
fn r4_reports_a_mangled_id_that_an_answer_after_only_the_id_shares() {
    // The empty string id gets a message with only the id, then its answer,
    // which R4 takes. The non-ASCII id comes back as "" too: that reply is
    // still a likely mangled id.
    let r = run(&["--fault", "no-outcome-then-answer-empty-id", "--fault", "mangles-odd-ids"], &["--only", "R4"]);
    expect(&r, "R4", "fail");
    let r4 = detail(&r, "R4");
    assert!(r4.contains(r#"response id(s) "" arrived meanwhile (likely id mangling)"#), "{r4}");
    // Alone, the pair is J2's and J5's finding, not R4's.
    only_fails(&fault("no-outcome-then-answer-empty-id"), &["J2", "J5"]);
}

#[test]
fn odd_id_failures_survive_later_unreadable_output() {
    let r = run(
        &["--fault", "drops-negative-ids", "--fault", "big-frame-after-drop", "--fault", "char-length"],
        &["--max-frame-mib", "1"],
    );
    expect(&r, "R4", "fail");
    expect(&r, "J3", "error");
    assert!(r.stdout.contains("-1"), "{}", r.stdout);
    assert!(r.stdout.contains("inspection limit"), "{}", r.stdout);
}

#[test]
fn r4_lists_only_ids_whose_waits_were_read_in_full() {
    // The reply to id 0 is a frame lspcheck skips, so it may have been
    // answered; the negative ids' waits come later, with nothing skipped, so
    // R4 still fails, and its detail lists the negative ids as unanswered and
    // id 0 as possibly answered unseen. The stand-in
    // sends the frame on reading the request, and lspcheck has the default
    // 5 s --timeout to skip it, so it can't spill into the later waits.
    let r = run(
        &["--fault", "oversized-reply-to-id-zero", "--fault", "drops-negative-ids"],
        &["--max-frame-mib", "1", "--only", "R4"],
    );
    expect(&r, "R4", "fail");
    let r4 = detail(&r, "R4");
    assert!(
        r4.starts_with(
            "delivered request id(s) -1, -2147483648 got no response with the exact id; \
             id(s) 0 may have been answered unseen, because a "
        ),
        "{r4}"
    );
    assert!(r4.contains("inspection limit (--max-frame-mib)"), "{r4}");
    assert_eq!(result_row(&r, "R4")["causes"], serde_json::json!(["min-integer", "minus-one"]));
}

#[test]
fn a_skipped_frame_before_exit_makes_r1_r2_r3_inconclusive() {
    // The plain request after the wrongly typed one is answered in a frame
    // over the limit, then the server exits: the skipped frame may have held
    // the answer, so R2 can't fail. Read whole, it passes.
    // The same holds for R1 and R3, whose plain requests follow a non-JSON body
    // and a large document.
    for id in ["R1", "R2", "R3"] {
        let r = run(&["--fault", "big-reply-then-exit"], &["--only", id, "--max-frame-mib", "1"]);
        expect(&r, id, "error");
        assert!(result_row(&r, id).get("causes").is_none());
        let r = run(&["--fault", "big-reply-then-exit"], &["--only", id]);
        expect(&r, id, "pass");
        assert!(result_row(&r, id).get("causes").is_none());
    }
}

#[test]
fn accepting_wrongly_typed_params_fails_r2() {
    let r = fault("accepts-wrong-params");
    only_fails(&r, &["R2"]);
    expect(&r, "R2", "fail");
    assert_eq!(result_row(&r, "R2")["causes"], serde_json::json!(["params:unexpected-result"]));
    assert!(r.stdout.contains("returned a result for parameters of the wrong types"), "{}", r.stdout);
}

#[test]
fn malformed_errors_fail_r2() {
    for (name, problem) in [
        ("wrong-params-null-error", "code isn't an integer"),
        ("wrong-params-string-code", "code isn't an integer"),
        ("wrong-params-large-code", "outside LSP's integer range"),
        ("wrong-params-missing-message", "message isn't a string"),
        ("wrong-params-numeric-message", "message isn't a string"),
        ("wrong-params-result-and-error", "both \"result\" and \"error\""),
    ] {
        let r = run(&["--fault", name], &["--only", "R2,J5"]);
        only_fails(&r, &["R2", "J5"]);
        expect(&r, "R2", "fail");
        assert_eq!(result_row(&r, "R2")["causes"], serde_json::json!(["params:malformed-response"]));
        expect(&r, "J5", "fail");
        assert_eq!(r.status, 1, "{name}\n{}", r.stdout);
        assert!(r.stdout.contains("returned a malformed response instead of an error"), "{name}\n{}", r.stdout);
        assert!(r.stdout.contains(problem), "{name}\n{}", r.stdout);
    }
    for args in [vec![], vec!["--fault", "wrong-params-other-code"]] {
        let r = run(&args, &["--only", "R2,J5"]);
        only_fails(&r, &[]);
        expect(&r, "R2", "pass");
        assert!(result_row(&r, "R2").get("causes").is_none());
        expect(&r, "J5", "pass");
        assert_eq!(r.status, 0, "{}", r.stdout);
    }
}

#[test]
fn exiting_on_wrongly_typed_params_fails_r2() {
    let r = fault("dies-on-wrong-params");
    only_fails(&r, &["R2"]);
    expect(&r, "R2", "fail");
    assert_eq!(result_row(&r, "R2")["causes"], serde_json::json!(["params:server-exit"]));
    assert!(r.stdout.contains("closed its stdout without responding"), "{}", r.stdout);
}

#[test]
fn r2_distinguishes_silence_from_exit_and_names_the_request() {
    for (fault, cause) in [
        ("dies-on-probe-after-wrong-params", "probe:server-exit"),
        ("silent-on-wrong-params", "params:unanswered"),
        ("silent-on-probe-after-wrong-params", "probe:unanswered"),
    ] {
        let r = run(&["--fault", fault], &["--only", "R2", "--timeout", "2"]);
        expect(&r, "R2", "fail");
        assert_eq!(result_row(&r, "R2")["causes"], serde_json::json!([cause]), "{}", r.stdout);
    }
}

#[test]
fn r2_observes_an_exit_even_when_a_child_holds_the_pipes_open() {
    for (fault, cause) in
        [("dies-on-wrong-params", "params:server-exit"), ("dies-on-probe-after-wrong-params", "probe:server-exit")]
    {
        let r = run(&["--fault", fault, "--fault", "hold-wrong-params-pipes"], &["--only", "R2", "--timeout", "2"]);
        expect(&r, "R2", "fail");
        assert!(detail(&r, "R2").contains("no response within"), "{}", r.stdout);
        assert_eq!(result_row(&r, "R2")["causes"], serde_json::json!([cause]), "{}", r.stdout);
    }
}

#[test]
fn non_json_bodies_are_rejected_or_ignored_without_losing_service() {
    let r = fault("parse-error-wrong-code");
    only_fails(&r, &["R1"]);
    expect(&r, "R1", "fail");
    expect(&r, "J2", "pass");
    expect(&r, "J5", "pass");
    assert!(
        r.stdout.contains("unmatched response with id null wasn't ParseError (-32700): error -32600"),
        "{}",
        r.stdout
    );

    let r = fault("silent-on-bad-json");
    only_fails(&r, &[]);
    expect(&r, "R1", "pass");
    assert!(r.stdout.contains("ignored the non-JSON body"), "{}", r.stdout);

    let r = fault("dies-on-bad-json");
    only_fails(&r, &["R1"]);
    expect(&r, "R1", "fail");
}

/// Runs R1 alone and compares its verdict and the causes in the JSON report,
/// which leaves the field out when there are none.
fn r1_causes(faults: &[&str], lspcheck_args: &[&str], verdict: &str, causes: &[&str]) -> Run {
    let standin_args: Vec<&str> = faults.iter().flat_map(|name| ["--fault", name]).collect();
    let r = run(&standin_args, &[&["--only", "R1"], lspcheck_args].concat());
    expect(&r, "R1", verdict);
    let want = (!causes.is_empty()).then(|| serde_json::json!(causes));
    assert_eq!(result_row(&r, "R1").get("causes"), want.as_ref(), "{faults:?}\n{}", r.stdout);
    r
}

#[test]
fn r1_failures_record_their_cause() {
    r1_causes(&["parse-error-wrong-code"], &[], "fail", &["wrong-response"]);
    r1_causes(&["bad-json-reply-after-probe"], &[], "fail", &["wrong-response"]);
    r1_causes(&["dies-on-bad-json"], &[], "fail", &["server-exit"]);
    r1_causes(&["dies-on-probe-after-bad-json"], &[], "fail", &["server-exit"]);
    let r = r1_causes(&["silent-on-probe-after-bad-json"], &["--timeout", "2"], "fail", &["unanswered"]);
    assert!(r.stdout.contains("didn't answer a plain request after the non-JSON body"), "{}", r.stdout);
}

#[test]
fn r1_records_lost_service_beside_a_wrong_response() {
    // The stand-in answers the body before it reads the plain request, so
    // both failures are seen whatever the timing.
    let wrong = "parse-error-wrong-code";
    for (lost, args, cause) in [
        ("dies-on-probe-after-bad-json", &[][..], "server-exit"),
        ("silent-on-probe-after-bad-json", &["--timeout", "2"][..], "unanswered"),
    ] {
        let r = r1_causes(&[wrong, lost], args, "fail", &[cause, "wrong-response"]);
        assert!(r.stdout.contains("wasn't ParseError (-32700): error -32600"), "{}", r.stdout);
    }
    // A server that exits once it has answered the plain request kept serving.
    r1_causes(&[wrong, "big-reply-then-exit"], &[], "fail", &["wrong-response"]);
    // Over the limit, the answer is skipped: the exit isn't shown to have come
    // before it, though the wrong response still fails.
    r1_causes(&[wrong, "big-reply-then-exit"], &["--max-frame-mib", "1"], "fail", &["wrong-response"]);
}

#[test]
fn r1_records_no_cause_without_a_failure() {
    r1_causes(&[], &[], "pass", &[]);
    r1_causes(&["silent-on-bad-json"], &[], "pass", &[]);
    r1_causes(&["bad-json-reply-at-shutdown", "parse-error-wrong-code"], &[], "error", &[]);
    // The skipped frame could have held the answer before the server exited.
    r1_causes(&["big-reply-then-exit"], &["--max-frame-mib", "1"], "error", &[]);
}

#[test]
fn r1_response_window_includes_queued_wrong_code_responses() {
    for faults in [
        vec!["--fault", "bad-json-reply-after-probe"],
        vec!["--fault", "parse-error-with-initialize", "--fault", "bad-json-reply-after-probe"],
    ] {
        let r = run(&faults, &["--only", "R1", "--strict"]);
        expect(&r, "R1", "fail");
        assert_eq!(r.status, 1, "{faults:?}\n{}", r.stdout);
        assert!(
            r.stdout.contains("unmatched response with id null wasn't ParseError (-32700): error -32600"),
            "{faults:?}\n{}",
            r.stdout
        );
    }
}

#[test]
fn r1_response_window_keeps_response_occurrences_separate() {
    let r = run(
        &["--fault", "parse-error-with-initialize", "--fault", "parse-error-wrong-code"],
        &["--only", "R1", "--strict"],
    );
    expect(&r, "R1", "fail");
    assert_eq!(r.status, 1, "{}", r.stdout);
    assert!(
        r.stdout.contains("unmatched response with id null wasn't ParseError (-32700): error -32600"),
        "{}",
        r.stdout
    );
}

#[test]
fn r1_response_window_lasts_until_exit_is_sent() {
    // The answer to the non-JSON body comes only with shutdown's, after the
    // plain request was answered. A ParseError then is the body's; another
    // code may be about shutdown, so it doesn't fail R1.
    let r = run(&["--fault", "bad-json-reply-at-shutdown", "--fault", "parse-error-wrong-code"], &["--only", "R1"]);
    expect(&r, "R1", "error");
    assert!(
        r.stdout.contains("unmatched response with id null wasn't ParseError (-32700): error -32600"),
        "{}",
        r.stdout
    );
    let r = run(&["--fault", "bad-json-reply-at-shutdown"], &["--only", "R1"]);
    expect(&r, "R1", "pass");
    assert!(r.stdout.contains("returned 1 ParseError (-32700) response(s) with id null"), "{}", r.stdout);
}

#[test]
fn a_null_id_error_read_after_shutdown_was_sent_leaves_r1_inconclusive() {
    // The body was answered with ParseError at once; the InternalError comes
    // as the server handles shutdown, so it may be about shutdown.
    let r = run(&["--fault", "null-id-error-at-shutdown"], &["--only", "R1"]);
    expect(&r, "R1", "error");
    assert!(r.stdout.contains("wasn't ParseError (-32700): error -32603"), "{}", r.stdout);
    assert!(r.stdout.contains("read after lspcheck wrote shutdown, so it may answer shutdown"), "{}", r.stdout);
}

#[test]
fn r1_response_window_excludes_earlier_parse_errors() {
    let r = run(&["--fault", "parse-error-with-initialize", "--fault", "silent-on-bad-json"], &["--only", "R1"]);
    expect(&r, "R1", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert!(r.stdout.contains("ignored the non-JSON body"), "{}", r.stdout);
}

#[test]
fn r1_response_window_preserves_lawful_replies_and_service() {
    for faults in [
        vec![],
        vec!["--fault", "silent-on-bad-json"],
        vec!["--fault", "reply-to-exit"],
        vec!["--fault", "await-progress-answer"],
        vec!["--fault", "trailing-fragment"],
        vec!["--fault", "big-reply-then-exit"],
        vec!["--fault", "parse-error-with-initialize"],
    ] {
        let r = run(&faults, &["--only", "R1,R2,R4,J1,J2,J6"]);
        expect(&r, "R1", "pass");
        expect(&r, "R2", "pass");
        expect(&r, "R4", "pass");
        expect(&r, "J1", "pass");
        expect(&r, "J6", "pass");
        if !faults.contains(&"parse-error-with-initialize") {
            expect(&r, "J2", "pass");
        }
        if !faults.contains(&"silent-on-bad-json") {
            assert!(r.stdout.contains("returned 1 ParseError (-32700) response(s)"), "{faults:?}\n{}", r.stdout);
        }
    }
}

#[test]
fn large_document_failure_and_transcript_replay() {
    let r = fault("dies-on-large-document");
    only_fails(&r, &["R3"]);
    expect(&r, "R3", "fail");

    let (r, transcripts, _keep) = run_with_transcripts(&[], &["--only", "R3"]);
    expect(&r, "R3", "pass");
    assert!(r.stdout.contains("following didOpen of a 4 MiB document"), "{}", r.stdout);
    let transcript = transcripts.join("large-document.jsonl");
    let out = replay(&transcript, &[], &[STANDIN]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("requests"), "{}", String::from_utf8_lossy(&out.stdout));
}

#[test]
fn output_skipped_after_r3s_wait_doesnt_excuse_a_missing_answer() {
    // The probe goes unanswered for its whole one-second wait, read in full.
    // The oversized log comes 3 s after it, while lspcheck waits up to 8 s to
    // see whether the server exits, so it can't have held the answer.
    let (r, transcripts, _dir) = run_with_transcripts(
        &["--fault", "silent-after-large-document"],
        &[
            "--only",
            "R3",
            "--startup-timeout",
            "1",
            "--exit-timeout",
            "8",
            "--large-document-mib",
            "2",
            "--max-frame-mib",
            "1",
        ],
    );
    expect(&r, "R3", "fail");
    assert!(r.server_stderr.contains("silent-after-large-document logging"), "{}", r.server_stderr);
    assert!(r.stdout.contains("didn't answer a plain request within 1 s"), "{}", r.stdout);
    // The case was exercised: the log began arriving after the probe's wait
    // and was skipped before lspcheck sent shutdown.
    let events: Vec<Value> = std::fs::read_to_string(transcripts.join("large-document.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let at = |pred: &dyn Fn(&Value) -> bool| events.iter().position(pred).unwrap_or_else(|| panic!("{events:?}"));
    let wrote = |method: &'static str| {
        move |e: &Value| e["dir"] == "out" && e["data"].as_str().is_some_and(|d| d.contains(&format!("\"{method}\"")))
    };
    let probe = at(&wrote("lspcheck/probe"));
    let shutdown = at(&wrote("shutdown"));
    let first_in = events[probe..].iter().position(|e| e["dir"] == "in").map(|i| probe + i).unwrap();
    let skipped = at(&|e| e["kind"] == "oversized");
    let ms = |i: usize| events[i]["t_ms"].as_f64().unwrap();
    assert!(ms(first_in) > ms(probe) + 1000.0, "{}, {}", ms(first_in), ms(probe));
    assert!(skipped < shutdown, "{skipped} {shutdown}");
}

#[test]
fn large_document_size_must_be_nonzero() {
    let output = Command::new(LSPCHECK).args(["--large-document-mib", "0", "--", STANDIN]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--large-document-mib"), "{stderr}");
    assert!(stderr.contains("invalid value"), "{stderr}");
}

#[test]
fn duplicate_and_unsent_responses_fail_j2() {
    // A duplicate or unasked reply in R1's window is J2's alone: only a
    // response with id null can answer a body without an id.
    only_fails(&fault("reply-twice"), &["J2"]);
    let r = fault("reply-unsent-id");
    only_fails(&r, &["J2"]);
    assert!(r.stdout.contains("which lspcheck never sent"), "{}", r.stdout);
}

#[test]
fn a_reply_to_a_notification_fails_j3() {
    let r = fault("reply-to-notification");
    only_fails(&r, &["J3"]);
    assert!(r.stdout.contains("a notification was answered"), "{}", r.stdout);
    // The replies were seen before the server stopped answering, so they
    // stand even though the probes that end J3's window go unanswered.
    let r = run(&["--fault", "reply-to-notification", "--fault", "exit-on-unknown-notification"], &[]);
    only_fails(&r, &["J3"]);
}

#[test]
fn a_skipped_reply_to_a_notification_makes_j3_inconclusive() {
    // The only reply to the unknown notifications is over the inspection
    // limit, so lspcheck can't say whether a notification was answered.
    let r = run(&["--fault", "big-reply-to-notification"], &["--max-frame-mib", "1"]);
    expect(&r, "J3", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
}

#[test]
fn replies_to_exit_and_out_of_range_ids_are_judged() {
    // A reply to `exit` answers a notification too.
    only_fails(&fault("reply-to-exit"), &["J3"]);
    // LSP's integer is signed 32-bit, ids included.
    let r = fault("out-of-range-id");
    only_fails(&r, &["J5"]);
    assert!(r.stdout.contains("2147483648"), "{}", r.stdout);
}

#[test]
fn a_server_waiting_on_its_own_request_after_exit_is_answered() {
    // The stand-in reads `exit` but handles it only once its progress request
    // is answered, as gopls does. lspcheck sends `exit` right after
    // `initialized`, so it must answer while waiting for the exit.
    let r = run(&["--fault", "await-progress-answer"], &["--only", "L6,L7"]);
    expect(&r, "L6", "pass");
    expect(&r, "L7", "pass");
}

#[test]
fn a_server_still_running_after_exit_is_inconclusive_when_frames_were_missed() {
    // A frame lspcheck couldn't read may have been a request the server is
    // still waiting on, so its not exiting can't be blamed on it.
    let r = run(&["--fault", "ignore-exit", "--fault", "bad-bodies"], &["--only", "L6,L7"]);
    expect(&r, "L6", "error");
    expect(&r, "L7", "error");
    assert!(r.stdout.contains("so it may be waiting on lspcheck"), "{}", r.stdout);
    let r = run(&["--fault", "ignore-exit"], &["--only", "L6,L7"]);
    expect(&r, "L6", "fail");
    expect(&r, "L7", "fail");
}

#[test]
fn unfinished_output_makes_exit_timeouts_inconclusive_after_cleanup() {
    let r = run(&["--fault", "inflated-on-exit"], &["--only", "L6,L7"]);
    expect(&r, "L6", "error");
    expect(&r, "L7", "error");
    for id in ["L6", "L7"] {
        assert!(result_row(&r, id).get("causes").is_none());
    }
    assert!(r.stdout.contains("so it may be waiting on lspcheck"), "{}", r.stdout);
}

// Unix only: the child the server leaves behind is stopped through its
// process group.
#[cfg(unix)]
#[test]
fn an_answer_lspcheck_is_still_writing_doesnt_hide_a_timely_exit() {
    // The server exits once lspcheck begins answering its request after
    // exit, and a child it leaves holds stdin unread, so the answer's write
    // runs to the exit deadline. The server was gone well before it.
    let (r, t, _keep) = run_with_transcripts(&["--fault", "answer-stuck-on-exit"], &["--only", "L6,L7"]);
    expect(&r, "L6", "pass");
    expect(&r, "L7", "pass");
    for scenario in ["lifecycle", "exit-without-shutdown"] {
        let transcript = std::fs::read_to_string(t.join(format!("{scenario}.jsonl"))).unwrap();
        assert!(transcript.contains("lspcheck's write stopped partway through a frame"), "{scenario}");
    }
}

// Unix only: the request comes in the same small write as the initialize
// result, which a pipe there delivers whole.
#[cfg(unix)]
#[test]
fn a_request_still_queued_at_the_exit_deadline_makes_a_running_server_inconclusive() {
    // lspcheck reads the server's request with its initialize result, before
    // it sends exit, and with no time to wait it is still queued at the
    // deadline. The server exits only once the request is answered, which
    // lspcheck does only past the deadline.
    let r = run(&["--fault", "request-with-initialize-result"], &["--only", "L7", "--exit-timeout", "0"]);
    expect(&r, "L7", "error");
    let l7 = detail(&r, "L7");
    let answered = "lspcheck answered its window/workDoneProgress/create request \"with-result\" only";
    assert!(l7.contains(answered) && l7.contains("past the 0 s deadline"), "{l7}");
}

#[test]
fn a_server_that_asks_on_its_way_out_passes_l6_and_l7() {
    // It asks after reading exit, and exits once lspcheck has answered.
    only_fails(&fault("ask-on-exit"), &[]);
}

#[test]
fn a_server_that_asks_on_exit_and_then_hangs_fails_l6_and_l7() {
    // Once its question is answered it has all it needs, as
    // lua-language-server has once its workspace/configuration request is.
    let r = run(&["--fault", "ask-on-exit-then-ignore"], &["--only", "L6,L7"]);
    for id in ["L6", "L7"] {
        expect(&r, id, "fail");
        let d = detail(&r, id);
        assert!(d.contains("s since lspcheck answered its window/workDoneProgress/create request \"exit-ask\""), "{d}");
    }
}

#[test]
fn a_server_that_keeps_asking_after_exit_is_inconclusive() {
    // It never stops for a whole timeout, so lspcheck can't tell whether it
    // would have exited had it stopped waiting on lspcheck's answers.
    let r = run(&["--fault", "requests-forever-after-exit"], &["--only", "L6,L7", "--exit-timeout", "1"]);
    for id in ["L6", "L7"] {
        expect(&r, id, "error");
        let d = detail(&r, id);
        assert!(d.contains("past the 1 s deadline, so the server may have been waiting on lspcheck"), "{d}");
    }
}

#[test]
fn a_server_request_reusing_an_unanswered_id_fails_j7() {
    // Both requests arrive in one write, before lspcheck has begun answering
    // the first, so the server can't have had its answer.
    let r = fault("reused-request-id");
    only_fails(&r, &["J7"]);
    assert!(r.stdout.contains("reused id 1 of its window/workDoneProgress/create request"), "{}", r.stdout);
    // Reusing it once the answer has come is lawful, and the clean stand-in
    // is seen to keep serving after lspcheck answers it.
    let r = fault("reuse-answered-request-id");
    expect(&r, "J7", "pass");
    assert!(r.stdout.contains("the server answered lspcheck's later requests after"), "{}", r.stdout);
}

/// The concurrent requests can't all be written by their deadline, because
/// the server stopped reading with a full pipe; that is lspcheck's problem,
/// not a missing reply. (The pipe arithmetic is Linux's.)
#[cfg(target_os = "linux")]
#[test]
fn concurrent_requests_that_cant_be_written_in_time_are_an_error() {
    // The server stops reading before `initialized` arrives, so `initialized`
    // and lspcheck's answer fill the pipe whatever the read grouping.
    for extra in [&[][..], &["--fault", "slow-reads"][..]] {
        let mut args = vec!["--fault", "fill-stdin-on-initialized"];
        args.extend_from_slice(extra);
        let r = run(&args, &["--timeout", "1", "--only", "J6"]);
        expect(&r, "J6", "error");
        assert!(r.stdout.contains("couldn't send a request"), "{}", r.stdout);
    }
}

#[test]
fn malformed_envelopes_fail_j5() {
    only_fails(&fault("no-jsonrpc-field"), &["J5"]);
    // These mangle the reply the $/ unknown request waits on, so J4 fails too:
    // a response with both result and error, or an error with a string code,
    // is not MethodNotFound either.
    only_fails(&fault("result-and-error"), &["J4", "J5"]);
    only_fails(&fault("string-error-code"), &["J4", "J5"]);
}

#[test]
fn dropping_a_concurrent_request_fails_j6() {
    // Protocol order decides this, not where the OS ended its reads: J6's batch
    // is the only one with a six-digit string id, and all four requests are
    // written before any reply is read, so the next frame is always there.
    let r = fault("drop-concurrent");
    only_fails(&r, &["J6"]);
    assert!(r.stdout.contains("were not answered"), "{}", r.stdout);
    assert!(r.server_stderr.contains("drop-concurrent dropped"), "{}", r.stdout);
}

#[test]
fn every_unanswered_concurrent_request_is_counted_after_the_stream_closes() {
    // The two numeric ids are answered, then the server reads both string-id
    // requests and exits without answering either. The stream closing mustn't
    // hide the second string id, which is just as unanswered.
    let r = run(&["--fault", "exit-after-concurrent-batch"], &["--only", "J6"]);
    expect(&r, "J6", "fail");
    assert!(r.stdout.contains("2 of 4"), "{}", r.stdout);
    assert!(r.stdout.contains("(the server closed its stdout)"), "{}", r.stdout);
}

#[test]
fn replying_to_a_notification_before_initialize_fails_l1() {
    for name in ["reply-to-pre-init-notification", "late-reply-to-pre-init-notification"] {
        let r = fault(name);
        only_fails(&r, &["L1"]);
        assert_eq!(result_row(&r, "L1")["causes"], serde_json::json!(["notification-reply"]));
        assert!(r.stdout.contains("a notification sent before initialize got a reply"), "{name}\n{}", r.stdout);
    }
}

#[test]
fn a_skipped_reply_to_a_notification_before_initialize_makes_l1_inconclusive() {
    // The reply is over the inspection limit, so lspcheck can't say the
    // notification went unanswered, though the request got its error.
    let r = run(&["--fault", "big-reply-to-pre-init-notification"], &["--only", "L1", "--max-frame-mib", "1"]);
    expect(&r, "L1", "error");
    assert!(result_row(&r, "L1").get("causes").is_none());
    assert!(r.stdout.contains("the notification may have been answered unseen"), "{}", r.stdout);
    // Read whole, the same reply fails L1.
    let r = run(&["--fault", "big-reply-to-pre-init-notification"], &["--only", "L1"]);
    expect(&r, "L1", "fail");
    assert!(r.stdout.contains("a notification sent before initialize got a reply"), "{}", r.stdout);
}

#[test]
fn a_frame_skipped_after_the_initialize_answer_leaves_l1_passing() {
    // The server can write the frame only once it has read initialized,
    // which lspcheck sends after reading the answer that ends L1's window.
    // It writes the frame before reading on, so lspcheck can't finish
    // sending the 1 MiB of settings after initialized until it has begun.
    let (path, _keep) = profile(&format!("[client]\nconfiguration = {{ large = \"{}\" }}\n", "x".repeat(1 << 20)));
    let r = run(
        &["--fault", "big-frame-on-initialized"],
        &["--profile", path.to_str().unwrap(), "--only", "L1", "--max-frame-mib", "1"],
    );
    expect(&r, "L1", "pass");
    assert!(result_row(&r, "L1").get("causes").is_none());
}

#[test]
fn a_second_initialize_must_get_an_error_and_leave_the_server_serving() {
    only_fails(&fault("reinitialize"), &["L3"]);
    // Exiting, or never answering, fails L3 alone: L5 asks a server that
    // got no second initialize.
    for name in ["exit-on-reinitialize", "ignore-reinitialize"] {
        let r = fault(name);
        only_fails(&r, &["L3"]);
        expect(&r, "L5", "pass");
    }
}

#[test]
fn l3_records_which_request_went_wrong() {
    for (fault, cause) in [
        ("reinitialize", "initialize:wrong-response"),
        ("reinitialize-error-no-message", "initialize:wrong-response"),
        ("reinitialize-error-wide-code", "initialize:wrong-response"),
        ("exit-on-reinitialize", "initialize:unanswered"),
        ("ignore-reinitialize", "initialize:unanswered"),
        ("silent-after-reinitialize", "probe:unanswered"),
    ] {
        let r = run(&["--fault", fault], &["--only", "L3", "--timeout", "2"]);
        expect(&r, "L3", "fail");
        assert_eq!(result_row(&r, "L3")["causes"], serde_json::json!([cause]), "{fault}\n{}", r.stdout);
    }
}

#[test]
fn l3_records_no_cause_unless_it_fails() {
    for (faults, verdict) in [
        (&[][..], "pass"),
        // No plain request was answered before either, so that isn't judged.
        (&["--fault", "ignore-unknown-requests"], "pass"),
        (&["--fault", "init-error"], "error"),
        // A frame begun before the second initialize may hold its answer.
        (&["--fault", "inflated-on-first-probe"], "error"),
    ] {
        let r = run(faults, &["--only", "L3", "--timeout", "2"]);
        expect(&r, "L3", verdict);
        assert!(result_row(&r, "L3").get("causes").is_none(), "{faults:?}\n{}", r.stdout);
    }
}

#[test]
fn the_workspace_uri_names_the_real_path() {
    // On macOS the temporary directory is reached through a symbolic link,
    // and on GitHub's Windows runners through a short name (RUNNER~1).
    let (_, t, _keep) = run_with_transcripts(&[], &["--only", "L4"]);
    let sent = sent_initializes(&t.join("lifecycle.jsonl"));
    let real = std::env::temp_dir().canonicalize().unwrap();
    let real = real.to_str().unwrap();
    let parent = lspcheck::checks::file_uri(std::path::Path::new(real.strip_prefix(r"\\?\").unwrap_or(real)));
    let root = sent[0]["rootUri"].as_str().unwrap();
    let parent = parent.trim_end_matches('/');
    assert!(root.starts_with(&format!("{parent}/lspcheck-")), "{root} isn't in {parent}");
    assert_eq!(sent[0]["workspaceFolders"][0]["uri"], root);
}

#[test]
fn a_malformed_error_for_the_second_initialize_fails_l3() {
    for (name, why) in [
        ("reinitialize-error-no-message", "an error whose message isn't a string"),
        ("reinitialize-error-wide-code", "an error code 2147483648, outside LSP's integer range"),
    ] {
        let r = fault(name);
        only_fails(&r, &["J5", "L3"]);
        assert!(r.stdout.contains(why), "{name}\n{}", r.stdout);
        assert!(r.stdout.contains("instead of a well-formed error"), "{name}\n{}", r.stdout);
    }
}

#[test]
fn an_invalid_request_without_a_message_fails_l5() {
    let r = fault("post-shutdown-error-no-message");
    only_fails(&r, &["J5", "L5"]);
    assert!(r.stdout.contains("an error whose message isn't a string"), "{}", r.stdout);
    assert!(r.stdout.contains("instead of InvalidRequest"), "{}", r.stdout);
    assert_eq!(result_row(&r, "L5")["causes"], serde_json::json!(["wrong-response"]));
}

#[test]
fn answering_requests_after_shutdown_fails_l5() {
    let r = fault("post-shutdown-results");
    only_fails(&r, &["L5"]);
    assert_eq!(r.status, 0, "L5 is a SHOULD check");
    assert_eq!(result_row(&r, "L5")["causes"], serde_json::json!(["wrong-response"]));
}

#[test]
fn staying_alive_after_the_end_of_input_fails_l8() {
    let r = fault("ignore-eof");
    only_fails(&r, &["L8"]);
    assert_eq!(r.status, 0, "L8 is a POLICY check");
}

#[test]
fn a_non_null_shutdown_result_fails_l4() {
    only_fails(&fault("shutdown-result"), &["L4"]);
    // LSP allows an error with a code and a message; without the message it
    // is neither that nor null.
    let r = run(&["--fault", "shutdown-error-no-message"], &["--only", "L4"]);
    expect(&r, "L4", "fail");
    assert!(r.stdout.contains("shutdown got an error whose message isn't a string"), "{}", r.stdout);
    // Nor is an error J5 fails for its code.
    let r = run(&["--fault", "shutdown-error-wide-code"], &["--only", "L4"]);
    expect(&r, "L4", "fail");
    assert!(r.stdout.contains("an error code 2147483648, outside LSP's integer range"), "{}", r.stdout);
}

#[test]
fn l4_records_how_shutdown_went_wrong() {
    for (faults, cause) in [
        (&["--fault", "shutdown-result"][..], "wrong-response"),
        (&["--fault", "shutdown-error-no-message"], "wrong-response"),
        (&["--fault", "shutdown-error-wide-code"], "wrong-response"),
        (&["--fault", "shutdown-method-not-found"], "wrong-response"),
        (&["--fault", "ignore-shutdown"], "unanswered"),
        (&["--fault", "exit-on-shutdown"], "premature-exit"),
        (&["--fault", "exit-on-shutdown", "--fault", "shutdown-exception"], "premature-exit"),
        // Only the wrong reply is reported when the server exits as well.
        (&["--fault", "exit-on-shutdown", "--fault", "shutdown-result"], "wrong-response"),
    ] {
        let r = run(faults, &["--only", "L4", "--timeout", "2"]);
        expect(&r, "L4", "fail");
        assert_eq!(result_row(&r, "L4")["causes"], serde_json::json!([cause]), "{faults:?}\n{}", r.stdout);
    }
}

#[test]
fn l4_records_no_cause_unless_it_fails() {
    for (fault, verdict) in [
        ("shutdown-exception", "pass"),
        // The reply may be in the frame that never ended.
        ("inflated-before-shutdown", "error"),
        // shutdown can't be written: J4's request already ended the server.
        ("exit-on-unknown-request", "error"),
    ] {
        let r = run(&["--fault", fault], &["--only", "L4", "--timeout", "2"]);
        expect(&r, "L4", verdict);
        assert!(result_row(&r, "L4").get("causes").is_none(), "{fault}\n{}", r.stdout);
    }
}

#[test]
fn method_not_found_for_shutdown_fails_l4() {
    // A well-formed error, but every server must implement shutdown.
    let r = run(&["--fault", "shutdown-method-not-found"], &["--only", "L4"]);
    expect(&r, "L4", "fail");
    assert!(r.stdout.contains("every server must implement shutdown"), "{}", r.stdout);
}

#[test]
fn exiting_on_shutdown_fails_l4_and_skips_l6() {
    let r = run(&["--fault", "exit-on-shutdown"], &["--only", "L4,L5,L6"]);
    expect(&r, "L4", "fail");
    expect(&r, "L5", "not-exercised");
    expect(&r, "L6", "not-exercised");
    assert!(result_row(&r, "L5").get("causes").is_none());
    // An error LSP allows for shutdown doesn't excuse exiting before exit.
    let r = run(&["--fault", "exit-on-shutdown", "--fault", "shutdown-exception"], &["--only", "L4,L6"]);
    expect(&r, "L4", "fail");
    assert!(r.stdout.contains("after replying to shutdown, before exit"), "{}", r.stdout);
}

#[test]
fn an_answer_begun_before_shutdown_is_written_whole() {
    // The answer is larger than a pipe holds, so it can't be written until
    // the server reads again, long after lspcheck stopped waiting for more.
    let (path, _keep) = profile(&format!("[client]\nconfiguration = {{ large = \"{}\" }}\n", "x".repeat(1 << 20)));
    let r = run(&["--fault", "slow-reader-at-startup"], &["--profile", path.to_str().unwrap(), "--only", "L5"]);
    expect(&r, "L5", "pass");
    assert!(result_row(&r, "L5").get("causes").is_none());
}

#[test]
fn crashing_on_a_request_after_shutdown_fails_l5() {
    // The server is still running after L5's wait, so the request is
    // delivered, and it exits without answering it.
    let r = fault("crash-after-shutdown");
    only_fails(&r, &["L5"]);
    assert!(r.stdout.contains("a request after shutdown went unanswered"), "{}", r.stdout);
    assert_eq!(result_row(&r, "L5")["causes"], serde_json::json!(["unanswered"]));
}

/// The status comes from before exit was sent, so it says nothing about how
/// the server handles exit. Linux, where lspcheck adopts the orphaned child,
/// so the server is known to have exited before its result arrives.
#[cfg(target_os = "linux")]
#[test]
fn an_exit_before_exit_was_sent_leaves_l7_not_exercised() {
    let r = run(&["--fault", "exit-before-initialize-reply"], &["--only", "L7"]);
    expect(&r, "L7", "not-exercised");
    assert!(r.stdout.contains("the server exited with status 1 before exit was sent"), "{}", r.stdout);
}

#[test]
fn a_wrong_exit_status_fails_l6_and_l7() {
    let r = fault("exit-status");
    only_fails(&r, &["L6", "L7"]);
    for id in ["L6", "L7"] {
        assert_eq!(result_row(&r, id)["causes"], serde_json::json!(["wrong-status"]));
    }
}

#[test]
fn ignoring_exit_fails_l6_and_l7() {
    let r = fault("ignore-exit");
    expect(&r, "L6", "fail");
    expect(&r, "L7", "fail");
    for id in ["L6", "L7"] {
        assert_eq!(result_row(&r, id)["causes"], serde_json::json!(["still-running"]));
    }
    // It still exits when its input ends, so its cleanup was tested there.
    expect(&r, "L8", "pass");
    expect(&r, "L9", "pass");
}

#[test]
fn ignoring_exit_and_the_end_of_input_leaves_l9_not_exercised() {
    // lspcheck had to stop it in every scenario, so cleanup is untested rather
    // than passed.
    let r = run(&["--fault", "ignore-exit", "--fault", "ignore-eof"], &[]);
    expect(&r, "L8", "fail");
    expect(&r, "L9", "not-exercised");
}

#[test]
fn an_orphaned_child_fails_l9() {
    let r = fault("orphan-child");
    only_fails(&r, &["L9"]);
    assert!(r.stdout.contains("lspcheck-stand"), "names the process:\n{}", r.stdout);
}

#[cfg(target_os = "linux")]
#[test]
fn a_child_that_leaves_the_group_with_a_non_utf8_name_still_fails_l9() {
    let r = fault("escaped-child");
    only_fails(&r, &["L9"]);
    assert!(r.stdout.contains("\u{fffd}standin"), "{}", r.stdout);
}

// Linux only: once its parent is stopped, only a subreaper can find and stop
// the grandchild.
#[cfg(target_os = "linux")]
#[test]
fn a_descendant_that_left_the_group_is_found_through_its_living_parent() {
    // The child stays in the server's group; the grandchild it starts calls
    // setsid. Allowing the child (by its kernel command name) doesn't allow
    // the grandchild.
    let name: String = std::path::Path::new(STANDIN).file_name().unwrap().to_str().unwrap().chars().take(15).collect();
    let (path, _keep) = profile(&format!("[allow]\ndescendants = [{name:?}]\n"));
    let r = with_profile(&["nested-escaped-child"], &path);
    only_fails(&r, &["L9"]);
    let l9 = detail(&r, "L9");
    assert!(l9.contains("still running after the server exited: pid ") && l9.contains("(\u{fffd}standin)"), "{l9}");
    assert!(l9.contains("allowed by the profile to outlive the server") && l9.contains(&format!("({name})")), "{l9}");
}

#[test]
fn a_cancelled_request_still_gets_exactly_one_response() {
    // A deferred request that is cancelled is never answered.
    let r = fault("cancelled-no-reply");
    only_fails(&r, &["C1"]);
    assert!(r.stdout.contains("no response after $/cancelRequest"), "{}", r.stdout);
    // A cancelled request that gets both the error and a result was answered twice.
    // It is also a second response to one request, which is J2's rule.
    let r = fault("cancelled-reply-twice");
    only_fails(&r, &["C1", "J2"]);
    assert!(r.stdout.contains("answered twice"), "{}", r.stdout);
}

#[test]
fn a_message_with_neither_result_nor_error_doesnt_answer_a_cancelled_request() {
    // It carries the request's id, but no outcome: the request is never
    // answered (C1), and the message is malformed (J5).
    let r = fault("cancelled-no-outcome");
    only_fails(&r, &["C1", "J5"]);
    let c1 = detail(&r, "C1");
    assert!(c1.contains("no response after $/cancelRequest"), "{c1}");
    assert!(c1.contains("a message with its id came, but it was a response that has neither \"result\" nor"), "{c1}");
    // Nor does one with both.
    let r = fault("cancelled-both");
    only_fails(&r, &["C1", "J5"]);
    assert!(detail(&r, "C1").contains("but it was a response that has both \"result\" and \"error\""), "{}", r.stdout);
}

#[test]
fn an_error_without_a_code_or_message_answers_nothing() {
    // J5's rules decide what counts as an answer, for C1 and R4 alike.
    let r = fault("cancelled-empty-error");
    only_fails(&r, &["C1", "J5"]);
    assert!(detail(&r, "C1").contains("but it was an error whose code isn't an integer"), "{}", r.stdout);
    let r = fault("empty-error-for-id-zero");
    only_fails(&r, &["R4", "J5"]);
    assert!(detail(&r, "R4").starts_with("delivered request id(s) 0 got no response"), "{}", r.stdout);
}

#[test]
fn c1_waits_past_a_message_with_only_the_id_for_the_answer() {
    // The answer after it satisfies C1. The message is J5's finding, and the
    // answer is a second response to the request for J2, but not for C1.
    let r = fault("cancelled-no-outcome-then-answer");
    only_fails(&r, &["J2", "J5"]);
    // An answer lspcheck skipped may be the one C1 waits for, so C1 can't
    // fail; the answer is big, and only the cancellation scenario has it.
    let r = run(
        &["--fault", "cancelled-no-outcome-then-answer", "--fault", "big-cancel-replies"],
        &["--max-frame-mib", "1", "--only", "C1"],
    );
    expect(&r, "C1", "error");
}

#[test]
fn a_late_second_answer_to_the_cancelled_request_fails_c1_not_c2() {
    // The second answer comes at shutdown, after every cancel C2 sent. None
    // of them named the cancelled request, so it is C1's finding (and a
    // duplicate for J2), not a reply to C2's cancels.
    let r = fault("late-duplicate-cancelled-answer");
    only_fails(&r, &["C1", "J2"]);
    assert!(detail(&r, "C1").contains("answered twice"), "{}", r.stdout);
}

#[test]
fn c2_cancels_a_finished_request_of_its_own_even_when_c1s_goes_unanswered() {
    // C1's request is never answered, but the plain request after it is, and
    // C2 cancels that one. The reply to its cancel is also a second response
    // to it (J2), so C2 can't say which it is.
    let r = run(&["--fault", "cancelled-no-reply", "--fault", "cancel-finished-reply"], &[]);
    passes_except(&r, &[("C1", "fail"), ("C2", "error"), ("J2", "fail")]);
    assert!(detail(&r, "C2").contains("for a finished request"), "{}", r.stdout);
}

#[test]
fn c2_cant_tell_a_reply_to_a_finished_requests_cancel_from_a_late_duplicate() {
    // Any second response to the finished request, after its cancel, may be
    // a late second answer to it: J2 fails it, and C2 can't say.
    let r = run(&["--fault", "defer-until-next", "--fault", "cancel-finished-other"], &[]);
    passes_except(&r, &[("C2", "error"), ("J2", "fail")]);
    assert!(detail(&r, "C2").contains("may be a late second answer"), "{}", r.stdout);
    // Even RequestCancelled: a server may send one for a request it was
    // still tidying up after, whatever it answered first.
    let r = run(&["--fault", "defer-until-next", "--fault", "cancel-finished-reply"], &[]);
    passes_except(&r, &[("C2", "error"), ("J2", "fail")]);
    assert!(detail(&r, "C2").contains("error -32800"), "{}", r.stdout);
}

#[test]
fn c2_counts_a_request_answered_after_a_message_with_only_its_id_as_finished() {
    // The plain request C2 cancels first gets a message with its id but no
    // outcome (J5), then its answer (a second response for J2). It is
    // finished, so C2 cancels it.
    let r = fault("no-outcome-then-answer-after-cancelled");
    passes_except(&r, &[("J2", "fail"), ("J5", "fail")]);
    assert!(detail(&r, "C2").contains("an id never sent and a finished request"), "{}", r.stdout);
}

#[test]
fn c2_fails_when_a_request_after_a_cancel_gets_only_its_id() {
    // After the cancel of an id never sent, the plain request gets a message
    // with its id but no outcome (J5) and never an answer.
    let r = run(&["--fault", "defer-until-next", "--fault", "no-outcome-after-unknown-cancel"], &[]);
    passes_except(&r, &[("C2", "fail"), ("C3", "error"), ("J5", "fail")]);
    let c2 = detail(&r, "C2");
    assert!(c2.contains("stopped answering"), "{c2}");
    assert!(c2.contains("a message with its id came, but it was a response that has neither"), "{c2}");
}

#[test]
fn c2_doesnt_cancel_a_request_that_got_only_its_id() {
    // The plain request C2 would cancel got a message with its id but no
    // outcome (J5), so it may still be pending, and a reply to its cancel
    // would be lawful. C2 cancels only the id never sent.
    let r = fault("no-outcome-then-cancelled");
    passes_except(&r, &[("C2", "error"), ("J5", "fail")]);
    assert!(detail(&r, "C2").starts_with("not exercised for a finished request"), "{}", r.stdout);
    // That case alone can still fail C2. The reply carries an id never sent
    // (J2).
    let r = run(&["--fault", "no-outcome-then-cancelled", "--fault", "cancel-unknown-reply"], &[]);
    passes_except(&r, &[("C2", "fail"), ("J2", "fail"), ("J5", "fail")]);
    assert!(detail(&r, "C2").contains("for an id never sent"), "{}", r.stdout);
}

#[test]
fn cancelling_an_unknown_or_finished_request_produces_nothing() {
    // Holding R's reply keeps C1's cancel from reaching a finished request, so
    // these faults act only on C2's cancels. The unknown id was reserved by
    // `fresh_id` but never sent, so the reply also carries an id lspcheck never
    // sent: J2's rule, as well as C2's.
    let r = run(&["--fault", "defer-until-next", "--fault", "cancel-unknown-reply"], &[]);
    only_fails(&r, &["C2", "J2"]);
    assert!(r.stdout.contains("for an id never sent"), "{}", r.stdout);
    // A server that stops answering might still send a reply to a cancel
    // later, so C3 can't be judged.
    let r = run(&["--fault", "defer-until-next", "--fault", "stop-after-unknown-cancel"], &["--only", "C2,C3"]);
    expect(&r, "C2", "fail");
    expect(&r, "C3", "error");
    assert!(r.stdout.contains("stopped answering"), "{}", r.stdout);
}

#[test]
fn an_answer_after_lspchecks_timeout_but_before_exit_still_answers_the_cancelled_request() {
    // `--timeout` is lspcheck's own limit: the one answer, sent before the
    // shutdown reply, still counts, and only once.
    let r = run(&["--fault", "cancelled-answer-at-shutdown"], &["--only", "C1,C2,C3", "--timeout", "1"]);
    expect(&r, "C1", "pass");
}

#[test]
fn a_request_after_the_cancels_answered_only_after_lspchecks_timeout_leaves_c2_inconclusive() {
    let r = run(
        &["--fault", "defer-until-next", "--fault", "answer-probes-at-shutdown"],
        &["--only", "C1,C2,C3", "--timeout", "1"],
    );
    expect(&r, "C2", "error");
    assert!(detail(&r, "C2").contains("answered only after lspcheck stopped waiting"), "{}", r.stdout);
    // The server didn't stop answering, so C3 is judged.
    expect(&r, "C3", "pass");
}

#[test]
fn a_late_answer_lspcheck_couldnt_read_leaves_c1_and_c2_inconclusive() {
    // An answer read before exit would have counted, so one in a frame too
    // large to read could have been it.
    let r = run(
        &["--fault", "cancelled-answer-at-shutdown", "--fault", "big-late-answers"],
        &["--only", "C1,C2,C3", "--timeout", "1", "--max-frame-mib", "1"],
    );
    expect(&r, "C1", "error");
    let r = run(
        &["--fault", "defer-until-next", "--fault", "answer-probes-at-shutdown", "--fault", "big-late-answers"],
        &["--only", "C1,C2,C3", "--timeout", "1", "--max-frame-mib", "1"],
    );
    expect(&r, "C2", "error");
}

#[test]
fn c3_reads_a_method_not_found_code_by_value() {
    // -32601.0 is the integer -32601, as J5 reads it.
    let r = fault("cancel-not-found-float");
    only_fails(&r, &["C3", "J3"]);
}

#[test]
fn replying_to_a_cancel_notification_fails_c3() {
    // The reply has no id, so it also answers a notification (J3).
    only_fails(&fault("reply-to-cancel"), &["C3", "J3"]);
}

#[test]
fn replies_to_cancels_after_the_next_answer_still_count() {
    // A plain request's answer doesn't order what a server says about a
    // cancel, so replies sent after it are judged too.
    let late = |faults: &[&str]| {
        let mut args = vec!["--fault", "defer-until-next", "--fault", "late-cancel-replies"];
        args.extend(faults.iter().flat_map(|f| ["--fault", f]));
        run(&args, &[])
    };
    // The unknown id was reserved but never sent, so J2 fails too; an id-less
    // reply to a cancel also answers a notification, which is J3's rule.
    only_fails(&late(&["cancel-unknown-reply"]), &["C2", "J2"]);
    only_fails(&late(&["reply-to-cancel"]), &["C3", "J3"]);
    // A second answer to the cancelled request, read before the cancels of
    // C2 were sent, is C1's finding, not C2's (and a duplicate for J2).
    let r = late(&["cancelled-reply-twice"]);
    only_fails(&r, &["C1", "J2"]);
    assert!(r.stdout.contains("answered twice"), "{}", r.stdout);
}

#[test]
fn a_skipped_frame_makes_cancellation_passes_inconclusive() {
    // The oversized replies to the cancels are skipped, so lspcheck can't say
    // they weren't replies.
    let r = run(
        &["--fault", "reply-to-cancel", "--fault", "big-cancel-replies"],
        &["--max-frame-mib", "1", "--only", "C1,C2,C3"],
    );
    for id in ["C1", "C2", "C3"] {
        expect(&r, id, "error");
    }
}

#[test]
fn c3_counts_only_id_less_replies_read_after_the_first_cancel() {
    // A reply to `initialized` read before any cancel was sent can't answer
    // one. If it is read only after the first cancel was written, it might
    // have answered either, so C3 can't be judged, but it doesn't fail.
    let r = fault("null-reply-after-first-probe");
    assert_ne!(r.verdicts["C3"], "fail", "{}", r.stdout);
    // It is read after `initialized` and before `exit`, so it answers a
    // notification, which J3 judges across the scenarios with well-formed
    // input.
    expect(&r, "J3", "fail");
}

#[test]
fn a_reply_to_initialized_read_after_the_first_cancel_leaves_c3_inconclusive() {
    let r = fault("initialized-reply-after-cancel");
    expect(&r, "C3", "error");
    expect(&r, "J3", "fail");
    assert!(r.verdicts.iter().all(|(id, v)| v == unremarkable(id) || id == "C3" || id == "J3"), "{}", r.stdout);
    // A malformed answer to shutdown still carries shutdown's id.
    expect(&run(&["--fault", "shutdown-no-jsonrpc"], &["--only", "C3"]), "C3", "pass");
}

#[test]
fn c3_counts_only_an_error_message_naming_the_cancel() {
    // An id-less error read after the first cancel mentions cancelRequest
    // only in its data. That doesn't say it answers a cancel rather than
    // `initialized`, so C3 can't be judged; it answers a notification either
    // way (J3).
    let r = fault("cancel-decoy");
    passes_except(&r, &[("C3", "error"), ("J3", "fail")]);
    // A message naming a longer method that begins with `$/cancelRequest`
    // doesn't name the cancel either.
    let r = fault("cancel-lookalike");
    passes_except(&r, &[("C3", "error"), ("J3", "fail")]);
}

#[test]
fn c3_counts_only_a_method_not_found_naming_the_cancel() {
    // An InternalError naming `$/cancelRequest` may be `initialized` failing
    // to set up cancellation rather than a reply to a cancel.
    let r = fault("cancel-named-internal-error");
    passes_except(&r, &[("C3", "error"), ("J3", "fail")]);
}

#[test]
fn a_frame_skipped_during_c1_leaves_c2_judged() {
    // The oversized log comes right after the cancelled request's answer, so
    // it is read before C2's cancels and can't be a reply to them.
    let r = run(
        &["--fault", "defer-until-next", "--fault", "big-frame-on-cancel"],
        &["--max-frame-mib", "1", "--only", "C1,C2,C3"],
    );
    expect(&r, "C1", "error");
    expect(&r, "C2", "pass");
    expect(&r, "C3", "error");
}

#[test]
fn a_frame_skipped_before_the_cancelled_request_doesnt_excuse_its_absence() {
    let r = run(
        &["--fault", "big-frame", "--fault", "cancelled-no-reply"],
        &["--max-frame-mib", "1", "--timeout", "3", "--only", "C1"],
    );
    expect(&r, "C1", "fail");
}

#[test]
fn a_frame_skipped_after_a_cancelled_request_went_unanswered_leaves_c1_inconclusive() {
    // The oversized frame comes after lspcheck stopped waiting for the
    // cancelled request, but an answer read before exit still counts, so it
    // could have been one.
    let r = run(
        &["--fault", "cancelled-no-reply", "--fault", "big-frame-after-drop"],
        &["--max-frame-mib", "1", "--timeout", "3", "--only", "C1,C2"],
    );
    expect(&r, "C1", "error");
    // It is read before C2's cancels, so C2 is still judged.
    expect(&r, "C2", "pass");
}

#[test]
fn a_server_that_stops_reading_cant_stall_lspcheck() {
    let r = run(&["--fault", "block-on-config"], &["--startup-timeout", "2"]);
    expect(&r, "L2", "error");
    // Every scenario is bounded by the 2 s startup timeout plus cleanup (a
    // second or two); unbounded, it would hit the watchdog.
    let bound = Duration::from_secs(5) * lspcheck::checks::SCENARIOS.len() as u32;
    assert!(r.took < bound, "took {:?}, more than {bound:?}\n{}", r.took, r.stdout);
}

#[test]
fn output_past_the_budget_is_inconclusive_not_a_failure() {
    let r = run(&["--fault", "flood"], &["--max-output-mib", "1"]);
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    expect(&r, "F1", "error");
    assert_eq!(r.status, 2);
    // Within budget, the same server passes.
    only_fails(&fault("flood"), &[]);
}

#[test]
fn a_frame_past_the_inspection_limit_is_skipped_not_failed() {
    let r = run(&["--fault", "big-frame"], &["--max-frame-mib", "1"]);
    expect(&r, "F1", "error");
    expect(&r, "L2", "pass");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
}

#[test]
fn a_relative_server_path_is_resolved_before_entering_the_workspace() {
    let path = std::path::Path::new(STANDIN);
    let dir = path.parent().unwrap();
    let rel = format!("./{}", path.file_name().unwrap().to_str().unwrap());
    let r = run_command(&["--only", "L2"], &[&rel], Some(dir));
    expect(&r, "L2", "pass");
}

#[test]
fn only_runs_the_named_checks() {
    let r = run(&[], &["--only", "L4,L7"]);
    assert_eq!(r.verdicts.keys().cloned().collect::<Vec<_>>(), ["L4", "L7"]);
}

#[test]
fn only_a_cross_cutting_check_still_runs_every_scenario() {
    let r = run(&["--fault", "preinit-banner"], &["--only", "F1"]);
    expect(&r, "F1", "fail");
}

#[test]
fn cli_no_args_and_help_show_how_to_run_a_server() {
    let empty = output_with_watchdog(&mut Command::new(LSPCHECK));
    assert_eq!(empty.status.code(), Some(2));
    assert!(empty.stdout.is_empty());
    let guidance = String::from_utf8(empty.stderr).unwrap();
    for text in ["--only L1,L4 -- basedpyright-langserver --stdio", "--profile", "lspcheck list", "--help"] {
        assert!(guidance.contains(text), "{text}: {guidance}");
    }
    let help = output_with_watchdog(Command::new(LSPCHECK).arg("--help"));
    assert!(help.status.success() && help.stderr.is_empty());
    let text = String::from_utf8(help.stdout).unwrap();
    for part in ["--only L1,L4 --", "--brief", "--transcripts", "--timeout", "--mutate"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let bare = output_with_watchdog(Command::new(LSPCHECK).arg("my-server"));
    assert_eq!(bare.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bare.stderr).contains("-- <SERVER> [ARGS]..."));
}

#[cfg(unix)]
#[test]
fn cli_workspace_error_identifies_the_common_temporary_directory() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-tmp");
    let out =
        output_with_watchdog(Command::new(LSPCHECK).env("TMPDIR", &missing).args(["--only", "L1,L4", "--", STANDIN]));
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.matches("could not create a workspace").count(), 1, "{text}");
    assert!(text.contains("missing-tmp") && text.contains("writable") && text.contains("2 errors"), "{text}");
}

#[test]
fn cli_guidance_profiles_work_outside_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let lookup = |args: &[&str]| output_with_watchdog(Command::new(LSPCHECK).args(args).current_dir(dir.path()));
    let list = lookup(&["profile", "list"]);
    assert!(list.status.success() && list.stderr.is_empty());
    assert!(String::from_utf8(list.stdout).unwrap().lines().any(|line| line == "gopls"));

    // A matching local file must never override the embedded example.
    let path = dir.path().join("gopls.toml");
    std::fs::write(&path, "local profile").unwrap();
    let shown = lookup(&["profile", "show", "gopls"]);
    assert!(shown.status.success() && shown.stderr.is_empty());
    assert_eq!(shown.stdout, include_bytes!("../examples/profiles/gopls.toml"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "local profile");
    let bad = lookup(&["profile", "show", "./gopls.toml"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty() && String::from_utf8_lossy(&bad.stderr).contains("lspcheck profile list"));

    // The output is a complete, reusable profile. Override the server so
    // this test needs neither Go nor gopls.
    std::fs::write(dir.path().join("example.toml"), shown.stdout).unwrap();
    let r = run_command(&["--profile", "example.toml", "--only", "K1"], &[STANDIN], Some(dir.path()));
    assert_eq!(r.status, 0, "{}", r.stdout);
    expect(&r, "K1", "pass");
}

#[test]
fn cli_guidance_explain_uses_the_catalogue_and_rejects_unknown_ids() {
    let out = output_with_watchdog(Command::new(LSPCHECK).args(["explain", "L4"]));
    assert!(out.status.success() && out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    let check = lspcheck::checks::info("L4");
    assert!(text.contains(check.title) && text.contains(&lspcheck::checks::spec_url(check)), "{text}");
    assert!(text.contains("lspcheck --only L4") && text.contains("MethodNotFound"), "{text}");
    let bad = output_with_watchdog(Command::new(LSPCHECK).args(["explain", "L404"]));
    assert_eq!(bad.status.code(), Some(2));
    assert!(bad.stdout.is_empty() && String::from_utf8_lossy(&bad.stderr).contains("lspcheck list"));
}

#[cfg(target_os = "linux")]
#[test]
fn cli_guidance_redirect_failures_exit_two() {
    // Keep the watchdog's own capture files open. Redirect only the child.
    for (redirect, args) in [
        (r#"exec "$@" >/dev/full"#, &["profile", "show", "gopls"][..]),
        (r#"exec "$@" 2>/dev/full"#, &["explain", "unknown"]),
        (r#"exec "$@" 2>/dev/full"#, &["profile", "show", "unknown"]),
    ] {
        let out = output_with_watchdog(Command::new("sh").args(["-c", redirect, "sh", LSPCHECK]).args(args));
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn cli_guidance_progress_counts_only_attempted_scenarios_and_preserves_reports() {
    let (path, _keep) = profile("[allow]\nskip = [{ id = \"L7\", reason = \"covered elsewhere\" }]\n");
    let mut args = vec!["--profile", path.to_str().unwrap(), "--only", "L3,L4,L6,L7,M1", "--strict", "--brief"];
    let dir = tempfile::tempdir().unwrap();
    let server = [STANDIN, "--fault", "reinitialize"];
    let run_once = |args: &[&str]| run_command_in(args, &server, None, dir.path().join("transcripts"));
    let quiet = run_once(&args);
    assert!(quiet.stderr.is_empty(), "{}", quiet.stderr);
    args.push("--progress");
    let live = run_once(&args);
    assert_eq!(live.status, 1, "{}", live.stdout);
    assert_eq!(live.status, quiet.status);
    assert_eq!(live.report, quiet.report);
    assert_eq!(live.stdout, quiet.stdout);
    assert_eq!(
        live.stderr.lines().collect::<Vec<_>>(),
        ["lspcheck: [1/2] running lifecycle", "lspcheck: [2/2] running after-initialize"]
    );
    let skipped = run(&[], &["--only", "M1", "--progress"]);
    expect(&skipped, "M1", "skip");
    assert!(skipped.stderr.is_empty(), "{}", skipped.stderr);
}

#[test]
fn cli_guidance_progress_follows_cross_cutting_and_mutation_selection() {
    use lspcheck::checks::{MUTATION, SCENARIOS};
    // A launch attempt still counts, even though no transcript is written.
    let cross = run_command(&["--only", "F1", "--progress"], &["lspcheck-no-such-server"], None);
    assert_eq!(cross.status, 2);
    let scenarios: Vec<_> = SCENARIOS.iter().filter(|s| s.name != MUTATION).collect();
    assert_eq!(cross.stderr.lines().count(), scenarios.len());
    for (i, (line, s)) in cross.stderr.lines().zip(&scenarios).enumerate() {
        assert_eq!(line, format!("lspcheck: [{}/{}] running {}", i + 1, scenarios.len(), s.name));
    }

    // K1 asks about a mutation even if no M check is selected.
    let (path, _keep) = profile(MUTATION_PROFILE);
    let r = run(
        &[],
        &[
            "--profile",
            path.to_str().unwrap(),
            "--progress",
            "--only",
            "K1",
            "--mutate",
            "--mutation-seed",
            "17",
            "--mutation-cases",
            "1",
        ],
    );
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert_eq!(
        r.stderr.lines().collect::<Vec<_>>(),
        ["lspcheck: [1/2] running capabilities", "lspcheck: [2/2] running mutation"]
    );
}

#[test]
fn cli_one_startup_problem_keeps_all_verdicts_and_the_os_error() {
    let missing = "lspcheck-test-missing-language-server";
    let full = run_command(&[], &[missing], None);
    assert_eq!(full.status, 2);
    assert_eq!(full.stdout.matches("  ERROR ").count(), 1, "{}", full.stdout);
    assert_eq!(full.stdout.matches("could not start").count(), 1, "{}", full.stdout);
    assert!(full.stdout.contains("PATH"), "{}", full.stdout);
    assert!(full.stdout.contains("SKIP  M1"), "{}", full.stdout);
    let reason = result_row(&full, "L4")["detail"].as_str().unwrap();
    let (_, error) = reason.split_once(&format!("{missing}: ")).unwrap();
    assert!(full.stdout.contains(error));
    // A selection with only a cross-scenario result used to lose the OS error.
    let one = run_command(&["--only", "F1"], &[missing], None);
    assert_eq!(one.status, 2);
    assert_eq!(one.verdicts.len(), 1);
    expect(&one, "F1", "error");
    assert_eq!(result_row(&one, "F1")["detail"], "no scenario could start the server");
    assert!(one.stdout.contains(error) && one.stdout.contains("PATH"), "{}", one.stdout);
    let skipped = run_command(&["--only", "M1"], &[missing], None);
    assert_eq!(skipped.status, 0);
    assert!(!skipped.stdout.contains("ERROR"), "{}", skipped.stdout);
}

#[test]
fn cli_filtered_lifecycle_explains_a_refused_initialize() {
    let r = run(&["--fault", "init-error"], &["--only", "L4,L6"]);
    assert_eq!(r.status, 2);
    assert_eq!(r.verdicts.len(), 2);
    assert_eq!(r.stdout.matches("Required SDK is unavailable").count(), 1, "{}", r.stdout);
    assert!(r.stdout.contains("lifecycle.jsonl"), "{}", r.stdout);
    for id in ["L4", "L6"] {
        expect(&r, id, "error");
        assert_eq!(result_row(&r, id)["detail"], "the scenario ended before reaching this check");
    }
}

#[test]
fn cli_brief_preserves_reports_evidence_and_strict_status() {
    let dir = tempfile::tempdir().unwrap();
    let xml = dir.path().join("report.xml");
    let md = dir.path().join("summary.md");
    let transcripts = dir.path().join("trace");
    let mut args = vec!["--only", "L3,L4,M1", "--junit", xml.to_str().unwrap(), "--markdown", md.to_str().unwrap()];
    let server = [STANDIN, "--fault", "reinitialize"];
    let full = run_command_in(&args, &server, None, transcripts.clone());
    assert_eq!(full.status, 0, "{}", full.stdout);
    let junit = std::fs::read(&xml).unwrap();
    let markdown = std::fs::read(&md).unwrap();
    args.extend(["--brief", "--strict"]);
    let brief = run_command_in(&args, &server, None, transcripts);
    assert_eq!(brief.status, 1, "{}", brief.stdout);
    assert!(brief.stdout.contains("FAIL  L3") && brief.stdout.contains("after-initialize.jsonl"), "{}", brief.stdout);
    assert!(!brief.stdout.contains("PASS  L4") && !brief.stdout.contains("SKIP  M1"));
    assert_eq!(brief.stdout.lines().last(), full.stdout.lines().last());
    assert_eq!(brief.report, full.report);
    assert_eq!(std::fs::read(xml).unwrap(), junit);
    assert_eq!(std::fs::read(md).unwrap(), markdown);
}

#[test]
fn a_missing_server_is_an_error_not_a_failure() {
    let r = run_command(&[], &["/nonexistent/lspcheck-no-such-server"], None);
    assert_eq!(r.status, 2);
    // Every check but the mutation ones, which no run here judges.
    assert!(
        r.verdicts.iter().all(|(id, v)| v == if MUTATION_CHECKS.contains(&id.as_str()) { "skip" } else { "error" }),
        "{}",
        r.stdout
    );
}

#[test]
fn unreadable_frames_make_other_failures_inconclusive() {
    // Every frame has a NUL in a header, so no reply can be read: F1 fails,
    // and what that hides is an error, not a failure. Every scenario waits out
    // the startup timeout, so the usual 5 s would bring the run close to
    // WATCHDOG.
    let r = run(&["--fault", "all-nul-headers"], &["--startup-timeout", "2"]);
    expect(&r, "F1", "fail");
    for (id, v) in &r.verdicts {
        if id != "F1" {
            assert_ne!(v, "fail", "{id}\n{}", r.stdout);
        }
    }
}

#[test]
fn a_documents_scenario_that_cant_initialize_errors_every_document_check() {
    let r = run(&["--fault", "init-error"], &["--only", "D4,D5,D6"]);
    for id in ["D4", "D5", "D6"] {
        expect(&r, id, "error");
        let detail = r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap()["detail"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(detail.starts_with("initialize didn't succeed: "), "{id}: {detail}");
        assert!(!detail.contains("the scenario ended before reaching this check"), "{id}: {detail}");
    }
}

#[test]
fn a_server_that_doesnt_open_documents_skips_d1() {
    let r = fault("no-open-close");
    passes_except(
        &r,
        &[("D1", "skip"), ("D2", "skip"), ("D3", "skip"), ("D5", "skip"), ("D6", "skip"), ("R3", "fail")],
    );
    // D4 still runs: doc.txt on disk, never opened.
    assert!(r.stdout.contains("the document on disk (never opened)"), "{}", r.stdout);
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn requests_about_documents_that_arent_open_must_be_answered() {
    // The stand-in never answers a request about a document that isn't
    // open: D4 fails on the closed document's request. J2 judges responses
    // that arrived unasked, not requests that went unanswered, so it passes.
    let r = fault("ignore-unopened");
    expect(&r, "D4", "fail");
    only_fails(&r, &["D4"]);
    assert_eq!(r.status, 0, "D4 is a POLICY check\n{}", r.stdout);
    assert!(r.stdout.contains("went unanswered"), "{}", r.stdout);
}

#[test]
fn a_server_that_stopped_answering_at_the_second_document_leaves_d4_an_error() {
    // A is answered at both versions; the server stops at B's first request,
    // the latest before D4's, so D4's unanswered requests say nothing about
    // documents that aren't open.
    let r = fault("stop-at-crlf");
    passes_except(&r, &[("D4", "error")]);
    assert!(r.stdout.contains("the server had already stopped answering"), "{}", r.stdout);
}

#[test]
fn a_server_that_recovered_from_an_earlier_timeout_still_fails_d4() {
    // The first document request goes unanswered, then the server answers
    // the rest at both versions, then stops at the closed document. It had
    // recovered, so D4 fails rather than calling it a server that had
    // already stopped answering. K1's first request gets no response by the
    // end of the session either, which it can't judge.
    let r = run(&["--fault", "drop-first-request", "--fault", "stop-after-unopened"], &[]);
    passes_except(&r, &[("D4", "fail"), ("K1", "error")]);
    assert!(r.stdout.contains("the closed document went unanswered"), "{}", r.stdout);
}

#[test]
fn stopping_after_an_unopened_request_fails_d4() {
    // After a request about a document that isn't open, the stand-in stops
    // answering anything: D4's first such request goes unanswered, and so do
    // the requests after it. No other scenario sends such a request, so
    // nothing else fails.
    let r = fault("stop-after-unopened");
    expect(&r, "D4", "fail");
    only_fails(&r, &["D4"]);
    assert_eq!(r.status, 0, "D4 is a POLICY check\n{}", r.stdout);
}

#[test]
fn a_server_that_exits_on_did_close_fails_d4() {
    // The stand-in closes its stdin and exits with status 5 on reading
    // doc.txt's didClose. lspcheck's request about the closed document is
    // refused by the closed pipe, or written before it closed and never
    // answered: either way the exit, seen after didClose was delivered, is a
    // server that didn't keep serving, and D4 names it. What was read while
    // the documents were open is judged as usual, so nothing else fails.
    let r = fault("exit-on-close");
    only_fails(&r, &["D4"]);
    assert_eq!(r.status, 0, "D4 is a POLICY check\n{}", r.stdout);
    let d4 = detail(&r, "D4");
    assert!(d4.starts_with("the closed document"), "{d4}");
    assert!(d4.contains("the server exited with status 5"), "{d4}");
}

#[test]
fn d4_records_which_request_went_unanswered_or_lost_the_server() {
    for (faults, cause) in [
        (&["--fault", "ignore-unopened"][..], "closed:unanswered"),
        (&["--fault", "stop-after-unopened"], "closed:unanswered"),
        (&["--fault", "no-open-close", "--fault", "ignore-unopened"], "disk:unanswered"),
        (&["--fault", "ignore-missing"], "missing:unanswered"),
        (&["--fault", "no-open-close", "--fault", "ignore-missing"], "missing:unanswered"),
        (&["--fault", "stop-after-missing"], "plain:unanswered"),
        // Whether the request was refused or written before the exit, the
        // server was lost, so the cause doesn't depend on which came first.
        (&["--fault", "exit-on-close"], "closed:server-lost"),
        // The request is written and its wait runs out, but the exit is seen.
        (&["--fault", "exit-on-close-holding-pipes"], "closed:server-lost"),
        (&["--fault", "no-open-close", "--fault", "exit-on-unopened"], "disk:server-lost"),
        (&["--fault", "exit-on-missing"], "missing:server-lost"),
        (&["--fault", "exit-on-probe"], "plain:server-lost"),
    ] {
        let r = run(faults, &["--only", "D4", "--timeout", "2"]);
        expect(&r, "D4", "fail");
        assert_eq!(result_row(&r, "D4")["causes"], serde_json::json!([cause]), "{faults:?}\n{}", r.stdout);
        if faults.contains(&"exit-on-close-holding-pipes") {
            assert!(detail(&r, "D4").contains("the server exited with status 5"), "{}", r.stdout);
        }
    }
}

#[test]
fn d4_records_no_cause_unless_it_fails() {
    for (fault, verdict) in [
        ("unopened-error", "pass"),
        ("closed-from-disk", "pass"),
        ("stop-at-crlf", "error"),
        // A frame could have held the answer to D4's plain request.
        ("inflated-on-first-probe", "error"),
        ("init-error", "error"),
        ("no-capabilities", "skip"),
    ] {
        let r = run(&["--fault", fault], &["--only", "D4", "--timeout", "2"]);
        expect(&r, "D4", verdict);
        assert!(result_row(&r, "D4").get("causes").is_none(), "{fault}\n{}", r.stdout);
    }
}

#[test]
fn positions_spelled_as_decimals_are_lawful() {
    // `1.0` is the integer 1, to K2 and to the position checks alike, so
    // the positions are judged, and nothing fails.
    let r = fault("decimal-positions");
    only_fails(&r, &[]);
}

/// Asserts the methods D1, D3 and D5 record as causes: `None` where the
/// check didn't fail, so the report must have no `causes` at all.
fn position_causes(run: &Run, expected: [(&str, Option<&[&str]>); 3]) {
    for (id, methods) in expected {
        let row = result_row(run, id);
        assert_eq!(row["verdict"] == "fail", methods.is_some(), "{id}\n{}", run.stdout);
        assert_eq!(row.get("causes"), methods.map(|m| serde_json::json!(m)).as_ref(), "{id}\n{}", run.stdout);
    }
}

const PUBLISH: &str = "textDocument/publishDiagnostics";
const SYMBOLS: &str = "textDocument/documentSymbol";

#[test]
fn position_causes_leave_out_methods_only_another_check_blames() {
    // The duplicate symbols fail D1, but a counting fault explains them. Only
    // the mislabelled diagnostics show the change wasn't applied.
    let only = ["--only", "D1,D3,D5"];
    let r = run(&["--fault", "mislabelled-diagnostics", "--fault", "invalid-duplicate-symbols"], &only);
    position_causes(&r, [("D1", Some(&[SYMBOLS, PUBLISH])), ("D3", Some(&[PUBLISH])), ("D5", None)]);
    // The miscounted change fails D1 in more methods than the wrong line
    // split does, and leaves D3 inconclusive.
    let r = run(&["--fault", "lf-only-lines", "--fault", "codepoint-changes"], &only);
    expect(&r, "D3", "error");
    let split: &[&str] = &[SYMBOLS, "textDocument/foldingRange", PUBLISH];
    let all: &[&str] = &[
        "textDocument/documentHighlight",
        SYMBOLS,
        "textDocument/foldingRange",
        PUBLISH,
        "textDocument/selectionRange",
    ];
    position_causes(&r, [("D1", Some(all)), ("D3", None), ("D5", Some(split))]);
}

#[test]
fn positions_spelled_as_decimals_inside_a_character_fail_d1() {
    // Code-point counting, spelled as decimals: the positions are judged as
    // they are without the fraction. D1 and D6 fail, and D3 and D5 can't
    // blame the change or the line split.
    let r = run(&["--fault", "decimal-positions", "--fault", "codepoint-positions"], &[]);
    passes_except(&r, &[("D1", "fail"), ("D3", "error"), ("D5", "error"), ("D6", "fail")]);
    assert!(r.stdout.contains("inside a character of version 41"), "{}", r.stdout);
    assert!(r.stdout.contains("on a boundary if counted in code points"), "{}", r.stdout);
}

#[test]
fn positions_counted_in_the_wrong_units_fail_d1() {
    // Byte counting under UTF-16 runs past line ends (not judged) or lands
    // on boundaries after the change and on B; its selection ranges still
    // contain the positions, so D6 passes. Code-point counting lands inside
    // characters after the change and on B too, and its selection ranges
    // don't contain the positions: D1 and D6 fail, and each such position is
    // an in-line code-point offset, so D3 and D5 can't blame the change or
    // the line split: an error each.
    for (name, diagnosis, others) in [
        ("utf8-positions-as-utf16", "on a boundary if counted in UTF-8 bytes", &[][..]),
        (
            "codepoint-positions",
            "on a boundary if counted in code points",
            &[("D3", "error"), ("D5", "error"), ("D6", "fail")][..],
        ),
    ] {
        let r = fault(name);
        let mut expected = vec![("D1", "fail")];
        expected.extend_from_slice(others);
        passes_except(&r, &expected);
        assert_eq!(r.status, 1, "D1 is a MUST check");
        assert!(r.stdout.contains("inside a character of version 41"), "{name}\n{}", r.stdout);
        assert!(r.stdout.contains(diagnosis), "{name}\n{}", r.stdout);
    }
    // Counting UTF-16 units under UTF-8: the positions after the change are
    // invalid too, but each fits the changed text counted in UTF-16, so D3
    // can't tell a change-handling fault from a counting fault and is an
    // error; D1 carries the failure, and the selection ranges don't contain
    // the positions, so D6 fails too.
    let r = fault("utf16-positions-as-utf8");
    passes_except(&r, &[("D1", "fail"), ("D3", "error"), ("D5", "error"), ("D6", "fail")]);
    assert_eq!(r.status, 1, "D1 is a MUST check");
    assert!(r.stdout.contains("inside a character of version 41"), "{}", r.stdout);
    assert!(r.stdout.contains("on a boundary if counted in UTF-16 code units"), "{}", r.stdout);
    assert!(r.stdout.contains("can't tell a change-handling fault from a counting fault; see D1"), "{}", r.stdout);
}

#[test]
fn splitting_lines_the_wrong_way_fails_d1_and_d5() {
    // The detail names every wrong split a position fits, the fault's own
    // among them. The selection ranges, built on the wrong split, don't
    // contain the positions, so D6 fails too.
    for (name, split) in [
        ("lf-only-lines", "a line split at `\\n` only"),
        ("crlf-two-breaks", "`\\r\\n` counted as two breaks"),
        ("no-lone-cr", "not a lone `\\r`"),
    ] {
        let r = fault(name);
        only_fails(&r, &["D1", "D5", "D6"]);
        assert_eq!(r.status, 1, "D1, D5 and D6 are MUST checks");
        assert!(r.stdout.contains("under a line split the spec doesn't allow"), "{name}\n{}", r.stdout);
        assert!(r.stdout.contains(split), "{name}: {split}\n{}", r.stdout);
        if name == "lf-only-lines" {
            // The detail's three examples are all diagnostics.
            let methods: &[&str] = &[SYMBOLS, "textDocument/foldingRange", PUBLISH];
            position_causes(&r, [("D1", Some(methods)), ("D3", None), ("D5", Some(methods))]);
        }
    }
}

#[test]
fn a_change_the_server_doesnt_apply_fails_d1_and_d3() {
    // The old text's positions, labelled with the new version: some, on the
    // inserted emoji line, are on no boundary of the changed text counted any
    // way, but on a boundary of the text before the change. The selection
    // ranges, built on the old text, don't contain the positions of the
    // changed text, so D6 fails too.
    let r = fault("ignore-changes");
    only_fails(&r, &["D1", "D3", "D6"]);
    assert_eq!(r.status, 1, "D1, D3 and D6 are MUST checks");
    assert!(r.stdout.contains("(fits the text before the change)"), "{}", r.stdout);
    let methods: &[&str] = &[SYMBOLS, PUBLISH];
    position_causes(&r, [("D1", Some(methods)), ("D3", Some(methods)), ("D5", None)]);
}

#[test]
fn change_ranges_counted_in_code_points_fail_d1_and_d3_is_an_error() {
    // The stand-in replaces two emoji where lspcheck's range names one, so
    // its positions on line 0 land inside characters of the changed text.
    // Each is also an in-line offset of the changed text counted in code
    // points, so a server that applied the change and counts code points
    // would report the same: D3 can't blame the change, and D1 fails. The
    // selection ranges, counted in code points, don't contain the positions,
    // so D6 fails too.
    let r = fault("codepoint-changes");
    passes_except(&r, &[("D1", "fail"), ("D3", "error"), ("D6", "fail")]);
    assert!(r.stdout.contains("can't tell a change-handling fault from a counting fault"), "{}", r.stdout);
}

#[test]
fn diagnostics_of_the_previous_text_labelled_with_the_new_version_fail_d1_and_d3() {
    let r = fault("mislabelled-diagnostics");
    only_fails(&r, &["D1", "D3"]);
    assert_eq!(r.status, 1, "D1 and D3 are MUST checks");
    position_causes(&r, [("D1", Some(&[PUBLISH])), ("D3", Some(&[PUBLISH])), ("D5", None)]);
}

#[test]
fn a_dynamic_registration_of_the_sync_notifications_errors_d3() {
    // lspcheck declares no dynamic registration but answers it with success,
    // so the server may expect another sync kind: D3 is an error, not a
    // failure, and nothing else is affected.
    let r = fault("register-sync");
    passes_except(&r, &[("D3", "error")]);
    assert_eq!(r.status, 2, "D3's error is reported");
    assert!(r.stdout.contains("registered textDocument/didChange or didOpen dynamically"), "{}", r.stdout);
}

#[test]
fn code_point_positions_after_a_correct_change_are_a_counting_fault() {
    // The stand-in applies the change correctly but counts positions in code
    // points from the change on. The pre-change positions are correct (so
    // the pin holds), but the post-change positions are on boundaries of
    // version 42 counted in code points: a counting fault (D1's), not a
    // change-handling fault. D3 is an error, not a failure. The post-change
    // selection ranges, counted in code points, don't contain the positions,
    // so D6 fails too.
    let r = fault("codepoint-positions-after-change");
    passes_except(&r, &[("D1", "fail"), ("D3", "error"), ("D5", "error"), ("D6", "fail")]);
    position_causes(&r, [("D1", Some(&[PUBLISH])), ("D3", None), ("D5", None)]);
    assert_eq!(r.status, 1, "D1 is a MUST check");
    assert!(r.stdout.contains("can't tell a change-handling fault from a counting fault; see D1"), "{}", r.stdout);
}

#[test]
fn an_undeliverable_change_errors_d3_but_keeps_d1s_failure() {
    // The stand-in closes stdin before publishing version 41's diagnostics
    // with a position inside the first character, then exits. The closed
    // pipe makes didChange undeliverable, so D3 is an error, while D1's
    // failure stands and D2 still judges the diagnostic's version 41.
    // D4, D5 and D6 can't be judged: their writes are undeliverable too.
    let r = fault("close-stdin-before-change");
    passes_except(&r, &[("D1", "fail"), ("D3", "error"), ("D4", "error"), ("D5", "error"), ("D6", "error")]);
    assert_eq!(r.status, 1, "D1 is a MUST check");
    assert!(r.stdout.contains("couldn't send didChange"), "{}", r.stdout);
}

#[test]
fn positions_in_a_duplicate_response_are_judged_too() {
    // The first answer is valid; the second, a duplicate (J2's finding),
    // has a position inside a character. The stand-in does this at both
    // versions, so the server was seen miscounting before the change and no
    // alternative text explains the position after it: D3 can't blame the
    // change, and says so, while D1 carries the failure. (A late duplicate of
    // a request sent before the change may refer to either version, so D3
    // doesn't judge it at all.)
    let r = fault("invalid-duplicate-symbols");
    passes_except(&r, &[("D1", "fail"), ("J2", "fail"), ("D3", "error")]);
    position_causes(&r, [("D1", Some(&[SYMBOLS])), ("D3", None), ("D5", None)]);
    assert!(r.stdout.contains("can't tell a change-handling fault from a counting fault"), "{}", r.stdout);
}

#[test]
fn utf32_positions_leave_d1_not_exercised() {
    // No offset can fall inside a character in UTF-32.
    let r = fault("utf32-encoding");
    passes_except(&r, &[("D1", "not-exercised"), ("D3", "not-exercised"), ("D5", "not-exercised")]);
    assert!(r.stdout.contains("the server chose utf-32"), "{}", r.stdout);
    position_causes(&r, [("D1", None), ("D3", None), ("D5", None)]);
}

#[test]
fn a_frame_skipped_after_didopen_makes_a_d1_pass_inconclusive() {
    // The oversized log follows the diagnostics, so it might have held
    // positions; D1 can't pass.
    let r = run(&["--fault", "big-frame-on-open"], &["--max-frame-mib", "1"]);
    expect(&r, "D1", "error");
    assert!(result_row(&r, "D1").get("causes").is_none());
    // A position seen inside a character still fails.
    let r = run(&["--fault", "big-frame-on-open", "--fault", "codepoint-positions"], &["--max-frame-mib", "1"]);
    expect(&r, "D1", "fail");
    assert_eq!(result_row(&r, "D1")["causes"], serde_json::json!([SYMBOLS, PUBLISH]));
    // Within the limit, the same server passes.
    only_fails(&fault("big-frame-on-open"), &[]);
}

#[test]
fn diagnostics_versions_the_document_never_had_fail_d2() {
    // The stand-in labels diagnostics with its own counter instead of the
    // document's version; D1 still judges the positions against version 41,
    // since an unknown label makes every version sent a candidate. The
    // publish on didOpen, labelled 1, may predate the server's reading of
    // the didOpen, so isn't judged; the one on the change, labelled 2, is
    // read after answers to requests sent after the didOpen.
    let r = fault("diagnostics-own-version");
    only_fails(&r, &["D2"]);
    assert_eq!(r.status, 1, "D2 is a MUST check");
    assert!(r.stdout.contains("carries version 2, and lspcheck had sent 41 and 42"), "{}", r.stdout);
}

#[test]
fn a_diagnostics_version_beyond_the_document_fails_d2() {
    // One past the version lspcheck sent is not a version it had either.
    // The publish on didOpen, labelled 42, is read before anything shows
    // the server had read the didOpen, so it isn't judged; the one on the
    // change to 42, labelled 43, is read after the answers to requests sent
    // after the didOpen.
    let r = fault("future-diagnostics-version");
    only_fails(&r, &["D2"]);
    assert_eq!(r.status, 1, "D2 is a MUST check");
    assert!(r.stdout.contains("carries version 43, and lspcheck had sent 41 and 42"), "{}", r.stdout);
}

#[test]
fn diagnostics_without_a_version_leave_d2_not_exercised() {
    // No version at all is lawful, and gives D2 nothing to judge.
    let r = run(&["--fault", "unversioned-diagnostics"], &["--only", "D2"]);
    expect(&r, "D2", "not-exercised");
    assert!(r.stdout.contains("3 without a version, which is lawful"), "{}", r.stdout);
    // Nor is there anything when the server never publishes.
    expect(&run(&["--fault", "no-diagnostics"], &["--only", "D2"]), "D2", "not-exercised");
}

#[test]
fn a_version_for_a_uri_lspcheck_never_opened_isnt_judged() {
    // The foreign publish carries a version lspcheck never sent (999); it
    // names no document lspcheck opened, so D2 passes on the opened one.
    let r = run(&["--fault", "foreign-locations"], &["--only", "D2"]);
    expect(&r, "D2", "pass");
    assert!(
        r.stdout.contains("versioned diagnostics notification(s) named a version lspcheck had sent"),
        "{}",
        r.stdout
    );
}

// --- D6: selection-range containment ----------------------------------------

#[test]
fn a_selection_range_outside_its_position_fails_d6() {
    // The range is the word before the position, still on a boundary: it
    // doesn't contain the position. Only D6 fails.
    let r = fault("selection-outside");
    only_fails(&r, &["D6"]);
    assert_eq!(result_row(&r, "D6")["causes"], serde_json::json!(["position-outside"]));
    assert_eq!(r.status, 1, "D6 is a MUST check");
    assert!(r.stdout.contains("doesn't contain the position"), "{}", r.stdout);
}

#[test]
fn a_selection_range_outside_its_position_spelled_as_decimals_fails_d6() {
    // The same ranges as selection-outside, with `line` and `character`
    // spelled as `1.0`: D6 judges them, rather than counting them malformed.
    let r = run(&["--fault", "decimal-positions", "--fault", "selection-outside"], &[]);
    only_fails(&r, &["D6"]);
    assert!(r.stdout.contains("doesn't contain the position"), "{}", r.stdout);
}

#[test]
fn a_selection_range_request_cut_off_leaves_d6_an_error() {
    // Version 41's selection ranges are judged and fine; the server exits at
    // the first request at version 42, so that selectionRange request can't
    // be answered. D6 can't pass on half its evidence.
    let r = fault("exit-at-version-42");
    passes_except(&r, &[("D4", "error"), ("D5", "error"), ("D6", "error")]);
    assert!(result_row(&r, "D6").get("causes").is_none());
    assert!(r.stdout.contains("textDocument/selectionRange was cut off"), "{}", r.stdout);
}

#[test]
fn a_short_selection_range_result_fails_d6() {
    // One entry fewer than the positions: the array length doesn't match.
    // Only D6 fails.
    let r = fault("selection-short");
    only_fails(&r, &["D6"]);
    assert_eq!(result_row(&r, "D6")["causes"], serde_json::json!(["entry-count"]));
    assert_eq!(r.status, 1, "D6 is a MUST check");
    assert!(r.stdout.contains("entries for"), "{}", r.stdout);
}

#[test]
fn a_selection_parent_inside_its_child_fails_d6() {
    // The parent is a range strictly inside its child: it doesn't contain it.
    // Only D6 fails.
    let r = fault("selection-parent-inside");
    only_fails(&r, &["D6"]);
    assert_eq!(result_row(&r, "D6")["causes"], serde_json::json!(["parent-containment"]));
    assert_eq!(r.status, 1, "D6 is a MUST check");
    assert!(r.stdout.contains("doesn't contain"), "{}", r.stdout);
}

#[test]
fn d6_reports_each_broken_rule_once() {
    let r = run(
        &["--fault", "selection-short", "--fault", "selection-outside", "--fault", "selection-parent-inside"],
        &["--only", "D6"],
    );
    expect(&r, "D6", "fail");
    assert_eq!(
        result_row(&r, "D6")["causes"],
        serde_json::json!(["entry-count", "parent-containment", "position-outside"])
    );
}

#[test]
fn a_delayed_selection_reply_about_the_changed_text_passes_d6() {
    // Counted in UTF-8, the end of `name` (2,32) is past the end of line 2
    // once version 42 inserts a line before it (28 bytes). The stand-in holds
    // the first selectionRange until it has read that change, then answers
    // from the changed text: the parent ends at (2,28), which contains the
    // position clamped against version 42, though not against version 41.
    // The capabilities scenario changes no document, so K1's selectionRange
    // is never answered and K1 is an error; nothing else is affected.
    let r = run(&["--fault", "selection-from-changed-text", "--fault", "utf8-encoding"], &["--timeout", "2"]);
    assert!(r.server_stderr.contains("standin: answered the held selectionRange at version 42"), "{}", r.server_stderr);
    passes_except(&r, &[("K1", "error")]);
    assert!(result_row(&r, "D6").get("causes").is_none());
    assert!(detail(&r, "D6").contains("selectionRange went unanswered"), "{}", detail(&r, "D6"));
}

// --- replay -----------------------------------------------------------------

#[test]
fn replay_reproduces_a_clean_recording() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let started = Instant::now();
    let out = replay(&t.join("lifecycle.jsonl"), &["--timeout", "30"], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert!(started.elapsed() < Duration::from_secs(20), "replay took {:?}", started.elapsed());
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Every recorded reply was reproduced: nothing went unanswered.
    assert!(!stdout.contains("no reply"), "{stdout}");
    assert!(stdout.contains("result -> result"), "{stdout}");
    assert!(stdout.contains("error -32601 -> error -32601"), "{stdout}");
    assert!(stdout.contains("status 0 -> status 0"), "{stdout}");
    let replay_transcript = std::fs::read_to_string(t.join("lifecycle.replay.jsonl")).unwrap();
    assert!(!replay_transcript.contains("no reply to id"), "{replay_transcript}");
    // The replay's own transcript is written next to the input by default.
    assert!(t.join("lifecycle.replay.jsonl").exists());
}

#[test]
fn replay_shows_a_missing_reply_against_a_faulty_server() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let out = replay(&t.join("lifecycle.jsonl"), &[], &[STANDIN, "--fault", "ignore-unknown-requests"]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The unknown requests got errors in the recording and nothing in the replay.
    assert!(stdout.contains("error -32601 -> no reply"), "{stdout}");
    // The requests the faulty server does answer are still reproduced.
    assert!(stdout.contains("result -> result"), "{stdout}");
}

#[test]
fn replay_recreates_and_removes_the_workspace() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let ws = recorded_workspace(&t.join("framing.jsonl"));
    assert!(!ws.exists(), "the original workspace is gone");
    let out = replay(&t.join("framing.jsonl"), &[], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("recreated, removed"), "{stdout}");
    assert!(!ws.exists(), "the replay removes the workspace it recreated");
}

#[test]
fn replay_of_the_documents_scenario_recreates_its_document() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let transcript = t.join("documents.jsonl");
    // doc.txt is written after the scenario starts, so a later workspace
    // line records it.
    let last = std::fs::read_to_string(&transcript)
        .unwrap()
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["workspace"].is_string())
        .expect("a workspace line");
    assert!(last["files"]["doc.txt"].as_str().is_some_and(|t| !t.is_empty()), "{last}");
    let ws = recorded_workspace(&transcript);
    let out = replay(&transcript, &[], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("recreated, removed"), "{stdout}");
    assert!(stdout.contains("result -> result"), "{stdout}");
    assert!(!stdout.contains("no reply"), "{stdout}");
    assert!(!ws.exists(), "the replay removes the workspace it recreated");

    let second = replay(&t.join("documents.replay.jsonl"), &[], &[STANDIN]);
    assert_eq!(second.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&second.stderr));
    let second_transcript = std::fs::read_to_string(t.join("documents.replay.replay.jsonl")).unwrap();
    let workspace_line = second_transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["workspace"].is_string())
        .expect("replay records its recreated workspace");
    assert!(workspace_line["files"]["doc.txt"].as_str().is_some_and(|text| !text.is_empty()), "{workspace_line}");
}

#[test]
fn replay_refuses_a_non_empty_workspace() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let ws = recorded_workspace(&t.join("framing.jsonl"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("not-recorded.txt"), "x").unwrap();
    let out = replay(&t.join("framing.jsonl"), &[], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 2, "{}", String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(ws.to_str().unwrap()), "{stderr}");
    std::fs::remove_dir_all(&ws).unwrap();
}

#[test]
fn replay_refuses_to_overwrite_its_input() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let input = t.join("lifecycle.jsonl");
    let out = replay(&input, &["--transcript", input.to_str().unwrap()], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 2, "{}", String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(stderr.contains("--transcript"), "{stderr}");
    assert!(std::fs::read_to_string(&input).unwrap().contains("\"dir\":\"out\""));
}

#[test]
fn replay_refuses_an_existing_output_without_changing_it() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let input = t.join("lifecycle.jsonl");
    let output = t.join("chosen-output.jsonl");
    std::fs::write(&output, "preserve me").unwrap();
    let result = replay(&input, &["--transcript", output.to_str().unwrap()], &[STANDIN]);
    assert_eq!(result.status.code().unwrap_or(-1), 2);
    assert_eq!(std::fs::read_to_string(output).unwrap(), "preserve me");
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
}

#[cfg(unix)]
#[test]
fn replay_refuses_a_hard_link_to_its_input_as_output() {
    let (r, t, _keep) = run_with_transcripts(&[], &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let input = t.join("lifecycle.jsonl");
    let before = std::fs::read(&input).unwrap();
    let alias = t.join("input-hard-link.jsonl");
    std::fs::hard_link(&input, &alias).unwrap();
    let result = replay(&input, &["--transcript", alias.to_str().unwrap()], &[STANDIN]);
    assert_eq!(result.status.code().unwrap_or(-1), 2);
    assert_eq!(std::fs::read(&input).unwrap(), before);
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
}

#[test]
fn replay_does_not_send_the_next_write_before_a_skipped_step_gate() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("gate.jsonl");
    let request = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"method":"m"}"#);
    let response = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"result":null}"#);
    let server_answer = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":"cfg","result":[]}"#);
    let exit = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","method":"exit"}"#);
    let lines = [
        serde_json::json!({"t_ms":0,"dir":"out","data":String::from_utf8(request).unwrap()}).to_string(),
        serde_json::json!({"t_ms":10,"dir":"in","data":String::from_utf8(response).unwrap()}).to_string(),
        serde_json::json!({"t_ms":20,"dir":"out","data":String::from_utf8(server_answer).unwrap()}).to_string(),
        serde_json::json!({"t_ms":320,"dir":"out","data":String::from_utf8(exit).unwrap()}).to_string(),
        serde_json::json!({"t_ms":330,"dir":"meta","event":"exited","how":"status 0"}).to_string(),
    ];
    std::fs::write(&input, lines.join("\n")).unwrap();
    let output = replay(&input, &[], &[STANDIN, "--fault", "replay-gate"]);
    assert_eq!(output.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&output.stderr));
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(summary.contains("result -> result"), "{summary}");
    assert!(summary.contains("status 0 -> status 1"), "{summary}");
}

#[test]
fn replay_reports_reused_ids_as_separate_request_occurrences() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("reused-id.jsonl");
    let initialize = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let initialize_reply = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
    let probe = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"method":"m"}"#);
    let probe_reply = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601}}"#);
    let exit = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","method":"exit"}"#);
    let lines = [
        serde_json::json!({"t_ms":0,"dir":"out","data":String::from_utf8(initialize).unwrap()}).to_string(),
        serde_json::json!({"t_ms":1,"dir":"in","data":String::from_utf8(initialize_reply).unwrap()}).to_string(),
        serde_json::json!({"t_ms":2,"dir":"out","data":String::from_utf8(probe).unwrap()}).to_string(),
        serde_json::json!({"t_ms":3,"dir":"in","data":String::from_utf8(probe_reply).unwrap()}).to_string(),
        serde_json::json!({"t_ms":4,"dir":"out","data":String::from_utf8(exit).unwrap()}).to_string(),
    ];
    std::fs::write(&input, lines.join("\n")).unwrap();
    let output = replay(&input, &[], &[STANDIN]);
    assert_eq!(output.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&output.stderr));
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(summary.contains("1: result -> result"), "{summary}");
    assert!(summary.contains("1: error -32601 -> error -32601"), "{summary}");
}

#[test]
fn replay_marks_a_request_unattributable_when_its_id_is_still_pending() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("pending-id.jsonl");
    let request = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"method":"m"}"#);
    let response = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","id":1,"result":null}"#);
    let exit = lspcheck::transport::encode(br#"{"jsonrpc":"2.0","method":"exit"}"#);
    let combined = [request.as_slice(), request.as_slice()].concat();
    let lines = [
        serde_json::json!({"t_ms":0,"dir":"out","data":String::from_utf8(combined).unwrap()}).to_string(),
        serde_json::json!({"t_ms":1,"dir":"in","data":String::from_utf8(response).unwrap()}).to_string(),
        serde_json::json!({"t_ms":2,"dir":"out","data":String::from_utf8(exit).unwrap()}).to_string(),
    ];
    std::fs::write(&input, lines.join("\n")).unwrap();
    let output = replay(&input, &[], &[STANDIN]);
    assert_eq!(output.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&output.stderr));
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(summary.contains("not attributable (id reused while pending)"), "{summary}");
}

#[test]
fn replay_of_end_of_input_closes_stdin_at_the_recorded_point() {
    let (r, transcripts, _keep) = run_with_transcripts(&[], &["--only", "L8"]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let input = transcripts.join("end-of-input.jsonl");
    let recorded_exit = std::fs::read_to_string(&input)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["event"] == "exited")
        .expect("recorded exit")["how"]
        .as_str()
        .unwrap()
        .to_string();
    let output = replay(&input, &[], &[STANDIN]);
    assert_eq!(output.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&output.stderr));
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(summary.contains(&format!("{recorded_exit} -> {recorded_exit}")), "{summary}");
    assert!(!summary.contains("stopped by lspcheck"), "{summary}");
    let replayed = std::fs::read_to_string(transcripts.join("end-of-input.replay.jsonl")).unwrap();
    assert!(replayed.contains("\"event\":\"stdin closed\""), "{replayed}");
}

#[test]
fn replay_summary_lists_every_request_in_the_framing_recording() {
    let (r, transcripts, _keep) = run_with_transcripts(&[], &["--only", "F4"]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let recording = transcripts.join("framing.jsonl");
    let expected = recorded_request_count(&recording);
    assert_eq!(expected, 9, "the framing scenario's expected request count (F6 and F7 have their own)");
    let output = replay(&recording, &[], &[STANDIN]);
    assert_eq!(output.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&output.stderr));
    let count = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("    ") && line.contains(" -> "))
        .count();
    assert_eq!(count, expected, "{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn replay_of_a_transcript_without_a_workspace_notes_it() {
    let (r, t, _keep) = run_with_transcripts(&[], &["--only", "L6"]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    // An older transcript: the same bytes, minus the workspace line.
    let input = t.join("lifecycle.jsonl");
    let text = std::fs::read_to_string(&input).unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.contains("\"workspace\"")).collect();
    let old = t.join("old.jsonl");
    std::fs::write(&old, lines.join("\n") + "\n").unwrap();
    let out = replay(&old, &[], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("none recorded"), "{stdout}");
}

// --- profiles ---------------------------------------------------------------

/// A profile file holding `text`, in a directory kept alive by the returned guard.
fn profile(text: &str) -> (std::path::PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.toml");
    std::fs::write(&path, text).unwrap();
    (path, dir)
}

/// A TOML literal string holding `s` (no escapes, so Windows paths survive).
fn literal(s: &str) -> String {
    assert!(!s.contains('\''), "{s}");
    format!("'{s}'")
}

/// The stand-in with `faults`, checked with the profile at `path`.
fn with_profile(faults: &[&str], path: &std::path::Path) -> Run {
    let args: Vec<&str> = faults.iter().flat_map(|f| ["--fault", f]).collect();
    run(&args, &["--profile", path.to_str().unwrap()])
}

/// Replays `transcript` against the stand-in with `fault`, and asserts every
/// request's outcome is the one recorded.
fn replays_alike(transcript: &std::path::Path, fault: &str) -> String {
    let out = replay(transcript, &[], &[STANDIN, "--fault", fault]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let outcomes: Vec<&str> = stdout.lines().filter(|l| l.starts_with("    ") && l.contains(" -> ")).collect();
    assert!(!outcomes.is_empty(), "{stdout}");
    for line in outcomes {
        let (_, outcome) = line.split_once(": ").unwrap();
        let (recorded, replayed) = outcome.split_once(" -> ").unwrap();
        assert_eq!(recorded, replayed, "{stdout}");
    }
    stdout
}

#[test]
fn a_server_that_needs_initialization_options_is_an_error_without_them_and_passes_with_them() {
    let r = fault("needs-init-option");
    expect(&r, "L2", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    assert_eq!(r.status, 2);
    assert!(r.stdout.contains("refused to initialize"), "{}", r.stdout);

    // Every initialize carries them, the second one (L3) and the one after a
    // request before initialize (L1) included.
    let (path, _keep) = profile("[client]\ninitialization_options = { standin = \"ready\", depth = 2 }\n");
    let r = with_profile(&["needs-init-option"], &path);
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert_eq!(r.report["profile"], path.to_str().unwrap());
    assert!(r.stdout.lines().next().unwrap().ends_with(&format!("— profile {}", path.display())), "{}", r.stdout);
}

#[test]
fn a_server_that_needs_a_workspace_file_passes_with_inline_files() {
    let r = fault("needs-workspace-file");
    expect(&r, "L2", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    assert!(r.stdout.contains("needs standin.toml"), "{}", r.stdout);

    let (path, _keep) = profile(
        "[workspace]\nfiles = { \"standin.toml\" = \"require = \\\"src/lib.txt\\\"\\n\", \"src/lib.txt\" = \"x\" }\n",
    );
    let r = with_profile(&["needs-workspace-file"], &path);
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn a_server_that_needs_a_workspace_file_passes_with_a_fixture_and_replays() {
    // The fixture is found relative to the profile, and its nested file is
    // copied too (the stand-in requires it).
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-workspace.toml");
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    let server = [STANDIN, "--fault", "needs-workspace-file"];
    let r = run_command_in(&["--profile", path.to_str().unwrap()], &server, None, t.clone());
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    // The transcript records the fixture's files, so a replay recreates them
    // and the server initializes there as it did.
    let transcript = t.join("lifecycle.jsonl");
    let first = std::fs::read_to_string(&transcript).unwrap();
    let workspace: Value = first
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["workspace"].is_string())
        .unwrap();
    assert!(workspace["files"]["src/nested/lib.txt"].is_string(), "{workspace}");
    let stdout = replays_alike(&transcript, "needs-workspace-file");
    assert!(stdout.contains("result -> result"), "{stdout}");
}

#[test]
fn a_server_that_needs_settings_fails_without_them_and_passes_and_replays_with_them() {
    let r = run(&["--fault", "needs-configuration"], &["--only", "J4"]);
    expect(&r, "J4", "fail");
    assert_eq!(r.status, 1, "{}", r.stdout);
    assert!(r.stdout.contains("isn't configured"), "{}", r.stdout);

    let (path, _keep) = profile("[client.configuration.standin]\nmode = \"ready\"\n");
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    let server = [STANDIN, "--fault", "needs-configuration"];
    let r = run_command_in(&["--profile", path.to_str().unwrap()], &server, None, t.clone());
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    // The answer was looked up by section, and the settings were also sent
    // after `initialized`.
    assert!(r.server_stderr.contains("configuration answered with [\"ready\"]"), "{}", r.server_stderr);
    let transcript = t.join("lifecycle.jsonl");
    let text = std::fs::read_to_string(&transcript).unwrap();
    assert!(text.contains("workspace/didChangeConfiguration"), "{text}");
    // A replay answers the server's question from the recorded settings, so
    // it is served as it was.
    let stdout = replays_alike(&transcript, "needs-configuration");
    assert!(stdout.contains("error -32601 -> error -32601"), "{stdout}");
}

#[test]
fn the_profiles_command_is_used_when_none_follows_the_dashes() {
    let (path, _keep) =
        profile(&format!("[server]\ncommand = [{}, \"--fault\", \"wrong-unknown-error\"]\n", literal(STANDIN)));
    let r = run_command(&["--profile", path.to_str().unwrap()], &[], None);
    only_fails(&r, &["J4"]);
    assert_eq!(r.report["server"][2], "wrong-unknown-error");
    // A command after `--` wins.
    let r = run_command(&["--profile", path.to_str().unwrap()], &[STANDIN], None);
    only_fails(&r, &[]);
}

#[test]
fn allowed_descendants_dont_fail_l9_but_are_named() {
    // A name not on the list still fails, as without a profile.
    let (path, _keep) = profile("[allow]\ndescendants = [\"some-other-daemon\"]\n");
    let r = with_profile(&["orphan-child"], &path);
    only_fails(&r, &["L9"]);
    // The name lspcheck reports for the leftover: the kernel's 15-byte command
    // name on Linux, an executable path from ps on macOS, or the executable's
    // file name on Windows.
    let detail = r.report["results"].as_array().unwrap().iter().find(|c| c["id"] == "L9").unwrap()["detail"]
        .as_str()
        .unwrap()
        .to_string();
    let name = detail.split_once(" (").and_then(|(_, rest)| rest.split_once(')')).map(|(n, _)| n).unwrap();
    let basename = std::path::Path::new(name).file_name().unwrap().to_str().unwrap();
    assert!(basename.starts_with("lspcheck-stand"), "{detail}");
    assert!(!cfg!(windows) || name == "lspcheck-standin.exe", "{detail}");

    let before = r.report;
    std::fs::write(&path, format!("[allow]\ndescendants = [{name:?}]\n")).unwrap();
    let r = with_profile(&["orphan-child"], &path);
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert!(r.stdout.contains("allowed by the profile to outlive the server"), "{}", r.stdout);
    assert!(r.stdout.contains(&format!("({name})")), "{}", r.stdout);
    // Both policies allow exactly one process. The name changed in place.
    let (status, out, err) = compare_reports(&before, &r.report, &["--strict"]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert!(compare_row(&out, "FIXED").contains("L9"));
    assert!(err.contains("allow.descendants") && !err.contains(name) && !err.contains("some-other-daemon"), "{err}");
}

#[test]
fn a_skipped_check_is_reported_as_skip_and_hides_nothing_else() {
    // J4 fails on this fault and L9 is cross-cutting; both are skipped.
    let (path, _keep) = profile(
        "[[allow.skip]]\nid = \"J4\"\nreason = \"answers unknown requests its own way, see issue 7\"\n\
         [[allow.skip]]\nid = \"L9\"\nreason = \"helpers are cleaned up by the editor\"\n",
    );
    let r = with_profile(&["wrong-unknown-error", "exit-status"], &path);
    passes_except(&r, &[("J4", "skip"), ("L9", "skip"), ("L6", "fail"), ("L7", "fail")]);
    assert!(
        r.stdout.contains("skipped by the profile: answers unknown requests its own way, see issue 7"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("skipped by the profile: helpers are cleaned up by the editor"), "{}", r.stdout);
    // The skipped MUST failure doesn't count; L6 and L7 are SHOULD checks.
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert_eq!(r.verdicts.len(), lspcheck::checks::CATALOGUE.len());
}

#[test]
fn a_scenario_whose_checks_are_all_skipped_or_unselected_doesnt_run() {
    let (path, _keep) = profile("[allow]\nskip = [{ id = \"L7\", reason = \"exits 0 by design\" }]\n");
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    let r = run_command_in(&["--profile", path.to_str().unwrap(), "--only", "L6,L7"], &[STANDIN], None, t.clone());
    assert_eq!(r.verdicts.len(), 2, "{}", r.stdout);
    expect(&r, "L6", "pass");
    expect(&r, "L7", "skip");
    assert!(t.join("lifecycle.jsonl").exists());
    assert!(!t.join("exit-without-shutdown.jsonl").exists(), "L7's scenario ran");
}

#[test]
fn a_bad_profile_is_a_usage_error_before_any_server_starts() {
    let (path, keep) = profile("[server]\nrequest_timeout = 30\n");
    let transcripts = keep.path().join("t");
    let out = Command::new(LSPCHECK)
        .args(["--profile", path.to_str().unwrap(), "--transcripts", transcripts.to_str().unwrap(), "--", STANDIN])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("server.request_timeout") && stderr.contains("line 2"), "{stderr}");
    assert!(stderr.contains(&path.display().to_string()), "{stderr}");
    assert!(out.stdout.is_empty(), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(!transcripts.exists(), "nothing was set up for a run");
}

/// `lspcheck [args] -- <stand-in>` with a transcripts directory, which
/// must not exist afterwards when lspcheck stops before any run.
fn usage_error(args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let transcripts = dir.path().join("t");
    let out = Command::new(LSPCHECK)
        .args(args)
        .args(["--transcripts", transcripts.to_str().unwrap(), "--", STANDIN])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{args:?}");
    assert!(out.stdout.is_empty(), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(!transcripts.exists(), "nothing was set up for a run");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const MUTATION_PROFILE: &str = "[workspace]\nfiles = { \"main.lua\" = \"local x = 1\\n\" }\n\
                                [document]\npath = \"main.lua\"\nlanguage_id = \"lua\"\n";

#[test]
fn the_mutation_checks_are_skipped_and_dont_change_the_exit_status() {
    // A valid [mutation] is inert without --mutate.
    let (path, _keep) = profile(&format!("{MUTATION_PROFILE}[mutation]\ncases = 3\n"));
    let r = run(&[], &["--profile", path.to_str().unwrap(), "--only", "M1,M2,M3"]);
    assert_eq!(r.verdicts.len(), 3, "{}", r.stdout);
    for id in MUTATION_CHECKS {
        expect(&r, id, "skip");
    }
    for result in r.report["results"].as_array().unwrap() {
        assert_eq!(result["detail"], lspcheck::checks::MUTATION_OFF, "{result}");
        assert_eq!(
            (&result["area"], &result["basis"], &result["scenario"]),
            (&"mutation".into(), &"POLICY".into(), &"mutation".into())
        );
    }
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert!(r.stdout.contains("SKIP  M2  POLICY"), "{}", r.stdout);
    // Only M checks were wanted, so no server ran.
    assert!(r.server_stderr.is_empty() && r.report["results"].as_array().unwrap().len() == 3);
    // A profile's own skip wins, with its reason.
    let (path, _keep) =
        profile(&format!("{MUTATION_PROFILE}[allow]\nskip = [{{ id = \"M3\", reason = \"answers drift\" }}]\n"));
    let r = run(&[], &["--profile", path.to_str().unwrap(), "--only", "M3"]);
    assert_eq!(r.report["results"][0]["detail"], "skipped by the profile: answers drift");
}

#[test]
fn help_lists_the_mutation_flags() {
    let out = Command::new(LSPCHECK).arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8_lossy(&out.stdout);
    for flag in ["--mutate", "--minimize", "--mutation-seed <N>", "--mutation-cases <N>"] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
}

#[test]
fn a_bad_mutation_setting_is_a_usage_error_before_any_server_starts() {
    let (path, _keep) = profile(MUTATION_PROFILE);
    let path = path.to_str().unwrap();
    let stderr = usage_error(&["--profile", path, "--mutate", "--mutation-cases", "1001"]);
    assert!(stderr.contains("--mutation-cases must be from 1 to 1000, not 1001"), "{stderr}");
    // The flags need --mutate.
    assert!(usage_error(&["--minimize"]).contains("--mutate"));
    for flag in ["--mutation-seed", "--mutation-cases"] {
        let stderr = usage_error(&["--profile", path, flag, "1"]);
        assert!(stderr.contains("--mutate"), "{flag}: {stderr}");
    }
    // A case that can't fit the run, with the request timeout from the command line.
    let (slow, _keep) = profile(&format!("{MUTATION_PROFILE}[mutation]\nrun_timeout = \"17m\"\n"));
    let stderr = usage_error(&["--profile", slow.to_str().unwrap(), "--mutate", "--timeout", "30"]);
    assert!(stderr.contains("up to 1055 s") && stderr.contains("mutation.run_timeout of 1020 s"), "{stderr}");
    // A bad [mutation] is refused with or without --mutate.
    let (bad, _keep) = profile(&format!("{MUTATION_PROFILE}[mutation]\noperators = [\"explode\"]\n"));
    for args in [&["--profile", bad.to_str().unwrap()][..], &["--profile", bad.to_str().unwrap(), "--mutate"]] {
        let stderr = usage_error(args);
        assert!(stderr.contains("mutation.operators: \"explode\" isn't an operator"), "{stderr}");
    }
}

#[test]
fn a_run_timeout_leaving_little_room_to_start_cases_is_warned_of_but_runs() {
    // At a 2 s timeout the fixture's case budget is 53 s: 100 s leaves 47 s
    // in which a case can start.
    let (path, _keep) = mutation_variant(&[("[mutation]\n", "[mutation]\nrun_timeout = \"100s\"\n")]);
    let args = ["--timeout", "2", "--only", "M1,M2,M3"];
    let (r, _, _keep) = mutated_with(&path, &[], &args);
    assert_eq!(
        r.stderr,
        "lspcheck: warning: mutation.run_timeout of 100 s leaves 47 s in which a case can start (a case may take up \
         to 53 s with a request timeout of 2 s), so a slow machine may run fewer than the 4 cases asked; raise \
         run_timeout (at most 4h), or lower mutation.steps, mutation.requests_per_step or the request timeout\n"
    );
    for id in MUTATION_CHECKS {
        expect(&r, id, "pass");
    }
    assert_eq!((r.status, &r.report["mutation"]["cases_run"]), (0, &4.into()), "{}", r.stdout);
    // The fixture's default hour leaves plenty, and nothing is printed.
    let (r, _, _keep) = mutated(&[], &args);
    assert_eq!((r.status, r.stderr.as_str()), (0, ""), "{}", r.stdout);
}

/// The stand-in's mutation profile: one seed document, mutated only by
/// `unbalance-bracket`, four cases of up to two steps.
fn mutation_profile() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-mutation.toml").display().to_string()
}

/// The stand-in with `faults`, checked under `--mutate` with its mutation
/// profile and `args`, keeping the transcripts.
fn mutated(faults: &[&str], args: &[&str]) -> (Run, std::path::PathBuf, tempfile::TempDir) {
    let standin: Vec<&str> = faults.iter().flat_map(|f| ["--fault", f]).collect();
    let profile = mutation_profile();
    let mut lspcheck = vec!["--profile", profile.as_str(), "--mutate"];
    lspcheck.extend_from_slice(args);
    run_with_transcripts(&standin, &lspcheck)
}

/// The mutation plans a run recorded, without their times.
fn recorded_plans(transcripts: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(transcripts.join("mutation.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|v| v.get("mutation").cloned())
        .collect()
}

#[test]
fn the_clean_standin_survives_mutation() {
    let (r, t, _keep) = mutated(&[], &[]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert_eq!(
        r.report["mutation"],
        serde_json::json!({
            "seed": 20261111, "format": 1, "cases": 4, "cases_run": 4, "stopped": null, "isolated": [],
            "messages": {"errors": 0, "warnings": 0, "first": []}
        })
    );
    assert!(r.stdout.lines().next().unwrap().ends_with("— mutation seed 20261111, 4 cases"), "{}", r.stdout);
    // Nothing failed, so no case was run again alone.
    assert!(!t.join("mutation-case-0.jsonl").exists() && !r.stdout.contains(" alone: "), "{}", r.stdout);
    let m2 = &r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == "M2").unwrap()["detail"];
    assert!(m2.as_str().unwrap().contains("got a response; none with an error"), "{m2}");
    // M3 passed on evidence: every probe the stand-in offers had a stable
    // baseline and returned to it after each restoration.
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "all 4 case(s) that reached their restoration recovered; probes: textDocument/documentSymbol of main.lua, \
             textDocument/foldingRange of main.lua, publishDiagnostics of main.lua; slowest recovery "
        ),
        "{m3}"
    );
    assert!(
        m3.contains("; not used: textDocument/diagnostic of main.lua: the server doesn't advertise diagnosticProvider"),
        "{m3}"
    );
    // One plan per case, before it is sent, with the versions the steps sent.
    let plans = recorded_plans(&t);
    assert_eq!(plans.iter().map(|p| p["case"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 2, 3]);
    for plan in &plans {
        assert_eq!((&plan["format"], &plan["seed"]), (&1.into(), &20261111.into()));
        for step in plan["steps"].as_array().unwrap() {
            assert_eq!(step["document"], "main.lua");
            for edit in step["edits"].as_array().unwrap() {
                assert_eq!(edit["operator"], "unbalance-bracket", "{edit}");
            }
        }
    }
    // D1, D2 and D6 also passed on the mutation scenario's evidence, and say
    // so; K1 takes only a failure from it.
    for (id, evidence) in [
        ("D1", "PASS in the mutation scenario: "),
        ("D2", "PASS in the mutation scenario: "),
        ("D6", "PASS in the mutation scenario: "),
    ] {
        let d = detail(&r, id);
        assert!(d.starts_with("PASS in the documents scenario: ") && d.contains(evidence), "{id}: {d}");
    }
    assert!(
        detail(&r, "D1").contains("informative position(s) on character boundaries, counted in UTF-16 code units; ")
    );
    assert!(!detail(&r, "K1").contains("mutation"), "{}", detail(&r, "K1"));
    // The same seed plans the same cases.
    let (_, again, _keep) = mutated(&[], &[]);
    assert_eq!(recorded_plans(&again), plans);
    // A transcript of the scenario replays as it is.
    let out = replay(&t.join("mutation.jsonl"), &[], &[STANDIN]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn the_seed_and_case_flags_override_the_profile() {
    let (r, t, _keep) = mutated(&[], &["--mutation-seed", "7", "--mutation-cases", "1", "--only", "M1,M2,M3"]);
    assert_eq!(
        r.report["mutation"],
        serde_json::json!({"seed": 7, "format": 1, "cases": 1, "cases_run": 1, "stopped": null, "isolated": [],
            "messages": {"errors": 0, "warnings": 0, "first": []}})
    );
    expect(&r, "M1", "pass");
    let plans = recorded_plans(&t);
    assert_eq!((plans.len(), &plans[0]["seed"]), (1, &7.into()));
}

#[test]
fn minimize_confirms_a_smaller_k1_case_and_keeps_the_original_recordings() {
    let (path, profile_dir) = mutation_variant(&[("requests_per_step = 2", "requests_per_step = 4")]);
    let faults = ["method-not-found-while-unbalanced"];
    let args = ["--only", "K1", "--mutation-cases", "1"];
    let (plain, _, _plain) = mutated_with(&path, &faults, &args);
    let md = profile_dir.path().join("summary.md");
    let (r, dir, _keep) = mutated_with(
        &path,
        &faults,
        &["--only", "K1", "--mutation-cases", "1", "--minimize", "--markdown", md.to_str().unwrap()],
    );
    assert_eq!(r.status, 1, "{}", r.stdout);
    assert_eq!(r.report["results"], plain.report["results"]);
    assert_eq!(r.report["inputs"], plain.report["inputs"]);
    let m = &r.report["mutation"];
    assert_eq!(m["isolated"], plain.report["mutation"]["isolated"]);
    assert!(plain.report["mutation"].get("minimization").is_none());
    let reduction = &m["minimization"];
    assert_eq!(reduction["check"], "K1", "{reduction}");
    assert_eq!(reduction["case"], 0);
    assert_eq!(reduction["reduced"]["requests"], 1);
    assert_eq!(reduction["reduced"]["steps"], 1);
    assert!((5..=16).contains(&reduction["sessions"].as_u64().unwrap()));
    assert_eq!(reduction["transcript"], "mutation-case-0-minimized.jsonl");
    assert!(r.stdout.contains("textDocument/hover") && r.stdout.contains("minimized"), "{}", r.stdout);
    assert!(std::fs::read_to_string(md).unwrap().contains("mutation-case-0-minimized.jsonl"));
    let reduced = dir.join("mutation-case-0-minimized.jsonl");
    let original = dir.join("mutation-case-0.jsonl");
    assert!(recorded_request_count(&reduced) < recorded_request_count(&original));
    let sent = sent_messages(&reduced);
    let mut after = sent.iter().skip_while(|m| m.value["method"] != "textDocument/didChange").skip(1);
    assert_eq!(after.next().unwrap().value["method"], "textDocument/hover");
    assert_eq!(after.next().unwrap().value["method"], "textDocument/didChange");
    assert!(dir.join("mutation.jsonl").is_file());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
    assert!(replays_alike(&reduced, faults[0]).contains("error -32601 -> error -32601"));
}

#[test]
fn minimize_matches_the_m1_exit_on_the_same_step() {
    // Case 0 exits on the first of two planned steps. Only that step's
    // three edits and the requests actually sent count towards its size.
    let (path, _profile) = mutation_variant(&[
        ("seed = 20261111", "seed = 1"),
        ("steps = 2", "steps = 3"),
        ("requests_per_step = 2", "requests_per_step = 4"),
        (r#"["unbalance-bracket"]"#, r#"["unbalance-bracket", "unicode", "rename", "line-ends"]"#),
    ]);
    let (r, dir, _keep) = mutated_with(&path, &["exit-on-unbalanced"], &["--only", "M1", "--minimize"]);
    expect(&r, "M1", "fail");
    assert_eq!(r.status, 0, "{}", r.stdout);
    let reduction = &r.report["mutation"]["minimization"];
    assert_eq!(reduction["check"], "M1", "{reduction}");
    assert_eq!(reduction["original"]["steps"], 1);
    assert_eq!(reduction["original"]["edits"], 3);
    assert_eq!(reduction["reduced"]["steps"], 1);
    assert_eq!(reduction["reduced"]["edits"], 1);
    assert!(reduction["detail"].as_str().unwrap().contains("status 5"));
    let events = std::fs::read_to_string(dir.join(reduction["transcript"].as_str().unwrap())).unwrap();
    assert!(events.lines().any(|line| {
        let e: Value = serde_json::from_str(line).unwrap();
        e["event"] == "exited" && e["how"] == "status 5"
    }));
}

#[test]
fn minimize_needs_an_eligible_failure_and_time_for_isolation() {
    let (path, _profile) = mutation_variant(&[
        ("[mutation]\n", "[mutation]\nrun_timeout = \"353s\"\n"),
        ("[mutation.lexicon]", "[mutation.recovery]\nsettle_timeout = \"5m\"\n\n[mutation.lexicon]"),
    ]);
    for (faults, verdict) in [(&[][..], "pass"), (&["exit-on-unbalanced"][..], "fail")] {
        let (r, dir, _keep) = mutated_with(&path, faults, &["--only", "M1", "--mutation-cases", "1", "--minimize"]);
        expect(&r, "M1", verdict);
        let m = &r.report["mutation"];
        if verdict == "fail" {
            assert!(m["isolated"][0]["reproduced"].is_null());
            assert!(m["isolated"][0]["detail"].as_str().unwrap().contains("run_timeout"));
        }
        assert_eq!(m["minimization"]["sessions"], 0);
        assert!(m["minimization"]["reduced"].is_null());
        assert!(dir.join("mutation.jsonl").is_file());
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }
}

#[test]
fn minimize_preserves_an_existing_recording_and_the_exit_status() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("t");
    std::fs::create_dir(&dir).unwrap();
    let old = dir.join("mutation-case-0-minimized.jsonl");
    std::fs::write(&old, "{}\n").unwrap();
    let r = run_command_in(
        &["--profile", &mutation_profile(), "--mutate", "--minimize", "--only", "K1", "--mutation-cases", "1"],
        &[STANDIN, "--fault", "method-not-found-while-unbalanced"],
        None,
        dir,
    );
    assert_eq!(r.status, 1, "{}", r.stdout);
    let reduction = &r.report["mutation"]["minimization"];
    assert_eq!(reduction["reduced"]["requests"], 1);
    assert!(reduction["transcript"].is_null());
    assert!(r.stdout.contains("Could not save mutation-case-0-minimized.jsonl"));
    assert_eq!(std::fs::read_to_string(old).unwrap(), "{}\n");
}

#[cfg(unix)]
#[test]
fn minimize_discards_a_trial_that_does_not_repeat() {
    // Capabilities, mutation, isolation and the first smaller trial see
    // the fault. Every subsequent session gets a healthy server.
    let temp = tempfile::tempdir().unwrap();
    let counter = temp.path().join("runs");
    let dir = temp.path().join("t");
    let script = r#"
        printf x >> "$1"
        if [ "$(wc -c < "$1")" -le 4 ]; then
            exec "$2" --fault method-not-found-while-unbalanced
        fi
        exec "$2"
    "#;
    let r = run_command_in(
        &["--profile", &mutation_profile(), "--mutate", "--minimize", "--only", "K1", "--mutation-cases", "1"],
        &["sh", "-c", script, "server", counter.to_str().unwrap(), STANDIN],
        None,
        dir.clone(),
    );
    assert_eq!(r.status, 1, "{}", r.stdout);
    let reduction = &r.report["mutation"]["minimization"];
    assert!(r.stdout.contains("could not confirm"), "{}", r.stdout);
    assert!(reduction["reduced"].is_null() && reduction["transcript"].is_null());
    assert_eq!(reduction["sessions"].as_u64().unwrap() + 2, std::fs::metadata(counter).unwrap().len());
    assert!(dir.join("mutation-case-0.jsonl").exists());
    assert!(!dir.join("mutation-case-0-minimized.jsonl").exists());
}

#[test]
fn mutation_server_exit_records_early_stop_and_fails_m1() {
    let (r, _, _keep) = mutated(&["exit-on-unbalanced"], &[]);
    expect(&r, "M1", "fail");
    let m1 = &r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == "M1").unwrap()["detail"];
    let m1 = m1.as_str().unwrap();
    assert!(m1.starts_with("the server exited with status 5 during case 0, step 1 (unbalance-bracket at "), "{m1}");
    assert_eq!(r.report["mutation"]["cases_run"], 1);
    assert_eq!(r.report["mutation"]["stopped"].as_str(), Some(m1));
    // A request pending when it exited, or that it exited before reading,
    // is M1's, not M2's: nothing was answered after a mutation.
    expect(&r, "M2", "not-exercised");
    // No case reached its restoration, and the run stopped early.
    expect(&r, "M3", "error");
    let m3 = detail(&r, "M3");
    assert!(m3.starts_with(&format!("the run stopped before every case's recovery was judged: {m1}; ")), "{m3}");
    // Run alone, case 0 makes the server exit again. M3's error is the
    // run's, not the case's.
    assert_eq!(
        r.report["mutation"]["isolated"],
        serde_json::json!([
            {
                "case": 0, "transcript": "mutation-case-0.jsonl", "reproduced": true,
                "detail": "reproduced: M1 FAIL in case 0, step 1 (unbalance-bracket at 108)"
            }
        ])
    );
}

#[test]
fn an_isolated_transcript_that_cannot_be_written_leaves_the_report_alone() {
    // A directory where case 0's isolated transcript goes: the main run's
    // transcripts are written, the isolated run's can't be.
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    std::fs::create_dir_all(t.join("mutation-case-0.jsonl")).unwrap();
    let profile = mutation_profile();
    let server = [STANDIN, "--fault", "exit-on-unbalanced"];
    let r = run_command_in(&["--profile", profile.as_str(), "--mutate"], &server, None, t.clone());
    // The main run's verdicts and exit status, as without the directory.
    expect(&r, "M1", "fail");
    expect(&r, "M3", "error");
    assert_eq!(r.status, 2, "{}", r.stdout);
    assert!(t.join("mutation.jsonl").is_file());
    let isolated = r.report["mutation"]["isolated"].as_array().unwrap();
    assert_eq!(isolated.len(), 1, "{isolated:?}");
    let i = &isolated[0];
    assert_eq!((&i["case"], &i["transcript"], &i["reproduced"]), (&0.into(), &Value::Null, &true.into()), "{i}");
    let why = i["detail"].as_str().unwrap();
    let unwritten = format!(
        "reproduced: M1 FAIL in case 0, step 1 (unbalance-bracket at 108); its transcript couldn't be written: can't write {}: ",
        t.join("mutation-case-0.jsonl").display()
    );
    assert!(why.starts_with(&unwritten), "{why}");
    assert!(
        r.stdout.contains(&format!(
            "  mutation case 0 alone: {}; its transcript couldn't be written",
            "reproduced: M1 FAIL in case 0, step 1 (unbalance-bracket at 108)"
        )),
        "{}",
        r.stdout
    );
}

#[test]
fn a_skipped_frame_after_mutation_k1s_requests_leaves_k1_inconclusive() {
    // The first request about a mutated document with unbalanced brackets is
    // answered, and a MethodNotFound for it over the inspection limit follows
    // at shutdown. lspcheck skips that frame unread, and it may have been the
    // MethodNotFound that fails K1, so the mutation scenario's K1 is an error
    // although the capabilities scenario's passes.
    let fault = "big-method-not-found-after-unbalanced";
    let (r, _, _keep) = mutated(&[fault], &["--max-frame-mib", "1", "--only", "K1"]);
    expect(&r, "K1", "error");
    let detail = detail(&r, "K1");
    assert!(detail.starts_with("ERROR in the mutation scenario: inconclusive, because a "), "{detail}");
    assert!(
        detail.contains(
            "-byte frame is over lspcheck's 1048576-byte inspection limit (--max-frame-mib), so it wasn't checked: a \
             MethodNotFound for one of the "
        ),
        "{detail}"
    );
    assert!(
        detail.contains(
            " advertised request(s) about the mutated documents may have been in output lspcheck didn't see; PASS in \
             the capabilities scenario: "
        ),
        "{detail}"
    );
}

#[test]
fn output_past_the_budget_while_mutated_makes_m1_an_error_not_a_failure() {
    let (r, _, _keep) = mutated(&["flood-while-unbalanced"], &["--max-output-mib", "1"]);
    expect(&r, "M1", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    assert_eq!(r.status, 2, "{}", r.stdout);
}

#[test]
fn a_request_left_unanswered_after_a_mutation_fails_m2() {
    let (r, t, _keep) = mutated(&["ignore-while-unbalanced"], &["--timeout", "2", "--only", "M1,M2"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "fail");
    let m2 = &r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == "M2").unwrap()["detail"];
    assert!(m2.as_str().unwrap().contains("in case 0 got no response within 2 s (--timeout)"), "{m2}");
    // Every case fails M2; only the first three are run again alone.
    let isolated = r.report["mutation"]["isolated"].as_array().unwrap();
    assert_eq!(isolated.iter().map(|i| i["case"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 2]);
    for i in isolated {
        assert_eq!(i["reproduced"], true, "{i}");
        assert!(i["detail"].as_str().unwrap().starts_with("reproduced: M2 FAIL in textDocument/"), "{i}");
        assert!(t.join(i["transcript"].as_str().unwrap()).exists(), "{i}");
    }
    assert!(!t.join("mutation-case-3.jsonl").exists());
}

/// The versions and content changes of the `didChange` notifications a
/// transcript records, from `version` on. Each session has its own
/// workspace, so the URIs differ.
fn recorded_changes(transcript: &std::path::Path, version: i64) -> Vec<(i64, Value)> {
    recorded_messages(transcript, "out")
        .into_iter()
        .filter(|m| m["method"] == "textDocument/didChange")
        .map(|m| (m["params"]["textDocument"]["version"].as_i64().unwrap(), m["params"]["contentChanges"].clone()))
        .filter(|(v, _)| *v >= version)
        .collect()
}

/// The methods case 3 leaves unanswered under
/// `ignore-while-extra-square-bracket`, in the order they were sent.
const CASE_3_UNANSWERED: &str =
    "textDocument/selectionRange, textDocument/documentSymbol and textDocument/foldingRange";

#[test]
fn a_failing_case_is_run_again_alone_and_reproduces() {
    // Only case 3 inserts a `[`, and the stand-in ignores requests while a
    // document has more `[` than `]`: case 3 alone fails M2.
    let fault = "ignore-while-extra-square-bracket";
    let args = ["--timeout", "2", "--only", "M1,M2,M3"];
    let (r, t, _keep) = mutated(&[fault], &args);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "fail");
    expect(&r, "M3", "pass");
    assert!(detail(&r, "M2").contains("in case 3 got no response within 2 s (--timeout)"), "{}", detail(&r, "M2"));
    assert_eq!(
        r.report["mutation"]["isolated"],
        serde_json::json!([
            {
                "case": 3, "transcript": "mutation-case-3.jsonl", "reproduced": true,
                "detail": format!("reproduced: M2 FAIL in {CASE_3_UNANSWERED}")
            }
        ])
    );
    let alone = t.join("mutation-case-3.jsonl");
    assert!(
        r.stdout.contains(&format!(
            "  mutation case 3 alone: reproduced: M2 FAIL in {CASE_3_UNANSWERED}\n{}transcript: {}",
            " ".repeat(21),
            alone.display()
        )),
        "{}",
        r.stdout
    );
    // The isolated run plans case 3 as the main run did and sends the same
    // didChange notifications, versions included; and only those.
    let plans = recorded_plans(&t);
    let case_3: Vec<&Value> = plans.iter().filter(|p| p["case"] == 3).collect();
    let alone_plans: Vec<Value> = std::fs::read_to_string(&alone)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|v| v.get("mutation").cloned())
        .collect();
    assert_eq!(alone_plans.iter().collect::<Vec<_>>(), case_3);
    let first = case_3[0]["steps"][0]["version"].as_i64().unwrap();
    assert_eq!(recorded_changes(&alone, 0), recorded_changes(&t.join("mutation.jsonl"), first));
    // With no room left in the run for an isolated run, it isn't run, and the
    // verdicts are those of the run that isolated case 3. The case budget
    // with a 2 s timeout is 53 s; an isolated run may take the startup
    // timeout, twice the 5 min settle timeout and that budget.
    let (path, _keep) = mutation_variant(&[
        ("[mutation]\n", "[mutation]\nrun_timeout = \"353s\"\n"),
        ("[mutation.lexicon]", "[mutation.recovery]\nsettle_timeout = \"5m\"\n\n[mutation.lexicon]"),
    ]);
    let (cramped, cramped_t, _keep) = mutated_with(&path, &[fault], &args);
    assert_eq!(cramped.verdicts, r.verdicts, "{}", cramped.stdout);
    assert_eq!(detail(&cramped, "M2"), detail(&r, "M2"));
    assert_eq!(cramped.report["mutation"]["cases_run"], 4);
    let isolated = &cramped.report["mutation"]["isolated"];
    assert_eq!(
        (&isolated[0]["case"], &isolated[0]["transcript"], &isolated[0]["reproduced"]),
        (&3.into(), &Value::Null, &Value::Null),
        "{isolated}"
    );
    let why = isolated[0]["detail"].as_str().unwrap();
    assert!(
        why.starts_with("not run: mutation.run_timeout left ")
            && why.ends_with(" s, less than the 658 s an isolated run may take"),
        "{why}"
    );
    assert!(!cramped_t.join("mutation-case-3.jsonl").exists());
}

#[test]
fn a_case_that_fails_only_in_the_whole_run_is_not_reproduced_alone() {
    // The stand-in ignores requests after the session's fourth didChange,
    // case 1's first step. Alone, case 1 sends two: its failure is the
    // whole run's, and stays a failure. Its two requests have different
    // methods, and the isolation line names both.
    let (r, _, _keep) = mutated(&["ignore-after-fourth-change"], &["--timeout", "2", "--only", "M1,M2,M3"]);
    expect(&r, "M2", "fail");
    assert!(detail(&r, "M2").contains("in case 1 got no response within 2 s (--timeout)"), "{}", detail(&r, "M2"));
    assert_eq!(
        r.report["mutation"]["isolated"],
        serde_json::json!([{
            "case": 1, "transcript": "mutation-case-1.jsonl", "reproduced": false,
            "detail": "not reproduced: M2 FAIL in textDocument/foldingRange and workspace/symbol not seen again"
        }])
    );
}

#[test]
fn mutation_messages_are_reported_but_change_no_verdict() {
    // The stand-in shows an Error and logs a Warning on the session's fourth
    // didChange, case 1's first step. It also logs a Warning before answering
    // initialize and another on shutdown, neither during mutation.
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("report.md");
    let (clean, _, _keep) = mutated(&[], &[]);
    let (r, _, _keep) = mutated(&["mutation-error-message"], &["--markdown", markdown.to_str().unwrap()]);
    assert_eq!(r.verdicts, clean.verdicts, "{}", r.stdout);
    assert_eq!(r.status, clean.status, "{}", r.stdout);
    assert_eq!(
        r.report["mutation"]["messages"],
        serde_json::json!({"errors": 1, "warnings": 1, "first": [
            {"case": 1, "type": "error", "method": "window/showMessage", "message": "contained crash"},
            {"case": 1, "type": "warning", "method": "window/logMessage", "message": "recovered"},
        ]})
    );
    let line = r#"  server messages: 1 error, 1 warning during mutation (first ones, case 1, window/showMessage: "contained crash"; case 1, window/logMessage: "recovered")"#;
    assert_eq!(r.stdout.lines().nth(1), Some(line), "{}", r.stdout);
    let markdown = std::fs::read_to_string(markdown).unwrap();
    assert!(
        markdown.lines().any(|line| line
            == r#"Server messages: 1 error, 1 warning during mutation (first ones, case 1, window/showMessage: "contained crash"; case 1, window/logMessage: "recovered")"#),
        "{markdown}"
    );
    assert_eq!(clean.report["mutation"]["messages"], serde_json::json!({"errors": 0, "warnings": 0, "first": []}));
    assert!(!clean.stdout.contains("server messages"), "{}", clean.stdout);
}

#[test]
fn cases_with_a_failure_are_run_alone_before_cases_with_only_errors() {
    // The stand-in answers the first request after the first didChange, in
    // case 0, with a frame past --max-frame-mib: lspcheck may have missed
    // the answer, so case 0's M2 trouble is an error. Case 3 fails M2, as in
    // a_failing_case_is_run_again_alone_and_reproduces, and is run alone first.
    let (r, _, _keep) = mutated(
        &["oversized-after-first-change", "ignore-while-extra-square-bracket"],
        &["--max-frame-mib", "1", "--timeout", "2", "--only", "M1,M2"],
    );
    expect(&r, "M1", "pass");
    expect(&r, "M2", "fail");
    let isolated: Vec<(u64, &str)> = r.report["mutation"]["isolated"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["case"].as_u64().unwrap(), i["detail"].as_str().unwrap()))
        .collect();
    // M2's own detail names a request whose wait lspcheck read in full: case
    // 3's selectionRange, the first such, then the two other requests read in
    // full, and it says the hover may have been answered in the frame
    // lspcheck skipped rather than claiming the hover went unanswered.
    let m2 = detail(&r, "M2");
    assert!(
        m2.starts_with(
            "textDocument/selectionRange in case 3 got no response within 2 s (--timeout) and 2 more; \
             1 other may have been answered unseen, because a "
        ),
        "{m2}"
    );
    assert!(!m2.contains("hover"), "{m2}");
    // Alone, the oversized answer goes to case 3's workspace/symbol request,
    // sent in the same batch as foldingRange. lspcheck skipped the frame, so
    // either may have been answered in it: the label leaves both out and
    // names only the methods whose waits it read in full.
    let alone = "textDocument/selectionRange and textDocument/documentSymbol";
    assert_eq!(
        isolated,
        [
            (3, format!("reproduced: M2 FAIL in {CASE_3_UNANSWERED}, alone in {alone}").as_str()),
            (0, "reproduced: M2 ERROR in textDocument/hover")
        ]
    );
}

#[test]
fn a_case_without_a_stable_baseline_alone_is_not_known_to_reproduce() {
    // Once unbalanced, the stand-in adds a Warning to every publish, so with
    // `expect = "baseline"` each case fails M3 on pushed diagnostics. On a
    // didChange more than one version on, which only a case run alone after
    // others sends, it also publishes the opened text's diagnostics, labelled
    // with version 1, with a Warning added. Case 0 alone reproduces; case 1
    // alone has no stable baseline for pushed diagnostics, so M3 isn't judged
    // there, and whether it reproduced is unknown, not "not reproduced".
    let (path, _keep) =
        recovery_profile("expect = \"baseline\"\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"1s\"");
    let (r, _, _keep) = mutated_with(
        &path,
        &["warning-after-unbalanced", "late-baseline-on-version-jump"],
        &["--mutation-cases", "2", "--only", "M1,M2,M3"],
    );
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "fail");
    assert_eq!(
        r.report["mutation"]["isolated"],
        serde_json::json!([
            {
                "case": 0, "transcript": "mutation-case-0.jsonl", "reproduced": true,
                "detail": "reproduced: M3 FAIL in publishDiagnostics of main.lua"
            },
            {
                "case": 1, "transcript": "mutation-case-1.jsonl", "reproduced": null,
                "detail": "unknown: M3 FAIL in publishDiagnostics of main.lua not judged alone: no stable baseline for \
                           publishDiagnostics of main.lua"
            }
        ])
    );
}

#[test]
fn content_modified_answers_to_broken_source_are_lawful() {
    let (r, _, _keep) = mutated(&["content-modified-while-unbalanced"], &[]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let m2 = &r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == "M2").unwrap()["detail"];
    assert!(m2.as_str().unwrap().contains("errors by code: -32801 ×"), "{m2}");
}

/// The messages a transcript says went `dir` ("out" or "in"), in order.
fn recorded_messages(transcript: &std::path::Path, dir: &str) -> Vec<Value> {
    let mut reader = FrameReader::default();
    std::fs::read_to_string(transcript)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["dir"] == dir)
        .flat_map(|event| reader.feed(event["data"].as_str().unwrap().as_bytes()))
        .filter_map(|chunk| match chunk {
            Chunk::Frame { body, .. } => serde_json::from_slice(&body).ok(),
            _ => None,
        })
        .collect()
}

#[test]
fn answers_to_the_servers_requests_are_held_to_the_mutation_byte_cap() {
    // Each unbalancing change brings a configuration request whose answer is
    // about 25 MiB, so the third answer doesn't fit the 64 MiB cap.
    let fixture = std::fs::read_to_string(mutation_profile()).unwrap();
    let big = "x".repeat(256 * 1024);
    let (path, _dir) = profile(&format!("{fixture}\n[client.configuration]\nbig = '{big}'\n"));
    let (r, t, _keep) = run_with_transcripts(
        &["--fault", "configure-while-unbalanced"],
        &["--profile", path.to_str().unwrap(), "--mutate", "--only", "M1,M2"],
    );
    // lspcheck's bound, never a failure: the cases it didn't run are unjudged.
    expect(&r, "M1", "error");
    expect(&r, "M2", "error");
    assert!(r.verdicts.values().all(|v| v != "fail"), "{}", r.stdout);
    assert_eq!(r.status, 2, "{}", r.stdout);
    let stopped = r.report["mutation"]["stopped"].as_str().unwrap();
    assert!(
        stopped
            .starts_with("answers to the server's requests reached the scenario's written-bytes cap of 64 MiB before "),
        "{stopped}"
    );
    assert!(stopped.contains("lspcheck left the server's workspace/configuration request unanswered"), "{stopped}");
    let cases_run = r.report["mutation"]["cases_run"].as_u64().unwrap();
    assert!((1..4).contains(&cases_run), "{cases_run}");
    for id in ["M1", "M2"] {
        let result = r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap();
        assert!(result["detail"].as_str().unwrap().contains(stopped), "{id}: {}", result["detail"]);
    }

    let transcript = t.join("mutation.jsonl");
    let asked =
        recorded_messages(&transcript, "in").into_iter().filter(|m| m["method"] == "workspace/configuration").count();
    let sent = recorded_messages(&transcript, "out");
    let answers: Vec<&Value> =
        sent.iter().filter(|m| m["id"].as_str().is_some_and(|id| id.starts_with("configure-"))).collect();
    assert_eq!(answers.len(), 2, "{asked} asked");
    assert!(asked > answers.len());
    assert!(answers.iter().all(|a| a["result"].as_array().unwrap().iter().all(|item| item == big.as_str())));
    // The restoration and the shutdown are still sent, from their reserve,
    // and everything written fits the cap.
    let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
    assert!(methods.ends_with(&["textDocument/didChange", "shutdown", "exit"]), "{methods:?}");
    let clean = &sent.iter().find(|m| m["method"] == "textDocument/didOpen").unwrap()["params"]["textDocument"]["text"];
    let restoration = sent.iter().rfind(|m| m["method"] == "textDocument/didChange").unwrap();
    assert_eq!(&restoration["params"]["contentChanges"][0]["text"], clean);
    let written: usize = std::fs::read_to_string(&transcript)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["dir"] == "out")
        .map(|event| event["data"].as_str().unwrap().len())
        .sum();
    assert!(written <= lspcheck::checks::MUTATION_BYTES as usize, "{written}");
}

#[test]
fn an_answer_withheld_while_shutting_down_changes_no_mutation_verdict() {
    // M1's and M2's windows end before shutdown, so an answer the cap holds
    // back while lspcheck waits for the shutdown reply is only noted.
    // 256 copies of this setting are past the 64 MiB cap.
    let fixture = std::fs::read_to_string(mutation_profile()).unwrap();
    let big = "x".repeat(256 * 1024);
    let (path, _dir) = profile(&format!("{fixture}\n[client.configuration]\nbig = '{big}'\n"));
    let (r, t, _keep) = run_with_transcripts(
        &["--fault", "configure-on-shutdown"],
        &["--profile", path.to_str().unwrap(), "--mutate", "--only", "M1,M2"],
    );
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
    assert!(r.report["mutation"]["stopped"].is_null(), "{}", r.report["mutation"]);
    let transcript = t.join("mutation.jsonl");
    let notes = std::fs::read_to_string(&transcript).unwrap();
    assert!(notes.contains("lspcheck left the server's workspace/configuration request unanswered"));
    let received = recorded_messages(&transcript, "in");
    assert!(received.iter().any(|m| m["id"] == "configure-shutdown"));
    let sent = recorded_messages(&transcript, "out");
    assert!(!sent.iter().any(|m| m["id"] == "configure-shutdown"));
    let methods: Vec<&str> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
    let restored = methods.iter().rposition(|m| *m == "textDocument/didChange").unwrap();
    let (polls, rest) = methods[restored + 1..].split_at(methods.len() - restored - 3);
    assert_eq!(rest, ["shutdown", "exit"], "{methods:?}");
    assert!(
        !polls.is_empty()
            && polls.iter().all(|m| ["textDocument/documentSymbol", "textDocument/foldingRange"].contains(m)),
        "{methods:?}"
    );
}

fn result_row<'a>(r: &'a Run, id: &str) -> &'a Value {
    r.report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap_or_else(|| panic!("no {id}\n{}", r.stdout))
}

/// A check's detail in the JSON report.
fn detail(r: &Run, id: &str) -> String {
    result_row(r, id)["detail"].as_str().unwrap().to_owned()
}

/// The stand-in's mutation profile with `edits` made to its text.
fn mutation_variant(edits: &[(&str, &str)]) -> (std::path::PathBuf, tempfile::TempDir) {
    let mut text = std::fs::read_to_string(mutation_profile()).unwrap();
    for (old, new) in edits {
        assert!(text.contains(old), "{old}");
        text = text.replacen(old, new, 1);
    }
    profile(&text)
}

/// Like [`mutated`], with the profile at `path`.
fn mutated_with(
    path: &std::path::Path,
    faults: &[&str],
    args: &[&str],
) -> (Run, std::path::PathBuf, tempfile::TempDir) {
    let standin: Vec<&str> = faults.iter().flat_map(|f| ["--fault", f]).collect();
    let mut lspcheck = vec!["--profile", path.to_str().unwrap(), "--mutate"];
    lspcheck.extend_from_slice(args);
    run_with_transcripts(&standin, &lspcheck)
}

#[test]
fn a_position_inside_a_character_of_a_mutated_text_fails_d1() {
    // The stand-in counts positions in code points from its first change on.
    // The unicode operator puts astral characters before the seed's words,
    // so their positions land inside a character of the mutated text. The
    // documents scenario fails D1 too; the detail shows the mutation
    // scenario's failure, with the case of each position named.
    let (path, _keep) = mutation_variant(&[("operators = [\"unbalance-bracket\"]", "operators = [\"unicode\"]")]);
    let (r, _, _keep) = mutated_with(&path, &["codepoint-positions-after-change"], &[]);
    expect(&r, "D1", "fail");
    let d1 = detail(&r, "D1");
    let mutation = &d1[d1.find("FAIL in the mutation scenario: ").expect(&d1)..];
    assert!(mutation.contains("position(s) fall inside a character, counted in UTF-16 code units"), "{d1}");
    assert!(mutation.contains(": case ") && mutation.contains("(on a boundary if counted in code points)"), "{d1}");
    // Only the mutation scenario sees symbols inside a character. The
    // documents scenario's diagnostics alone fail D1 without `--mutate`.
    assert_eq!(result_row(&r, "D1")["causes"], serde_json::json!([SYMBOLS, PUBLISH]));
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
}

#[test]
fn a_diagnostics_version_never_sent_in_the_mutation_scenario_fails_d2() {
    // The stand-in labels diagnostics with its own counter. With one seed
    // document it would match the versions sent; with two, it runs ahead of
    // each. other.lua's publish on didOpen, labelled 2, may predate the
    // server's reading of that didOpen, so isn't judged; main.lua's on each
    // change are read after a publish labelled with a version lspcheck sent.
    // The documents scenario fails D2 too; the detail shows the mutation
    // scenario's failure. Its publishes never return to their
    // baseline, so pushed diagnostics aren't a recovery probe here: each
    // case, and each case run again alone, would wait out recovery_timeout.
    let (path, _keep) = mutation_variant(&[
        ("files = { \"main.lua\" = \"\"\"", "files = { \"other.lua\" = \"local x = (1)\\n\", \"main.lua\" = \"\"\""),
        ("[mutation]\n", "[mutation]\nfiles = [\"main.lua\", \"other.lua\"]\n"),
        (
            "[mutation.lexicon]",
            "[mutation.recovery]\nprobes = [\"textDocument/documentSymbol\", \"textDocument/foldingRange\"]\n\n[mutation.lexicon]",
        ),
    ]);
    let (r, _, _keep) = mutated_with(&path, &["diagnostics-own-version"], &[]);
    expect(&r, "D2", "fail");
    let d2 = detail(&r, "D2");
    let mutation = &d2[d2.find("FAIL in the mutation scenario: ").expect(&d2)..];
    assert!(mutation.contains("case 0: file:///"), "{d2}");
    assert!(mutation.contains("main.lua carries version 3, and lspcheck had sent 1 and 2 for it"), "{d2}");
}

#[test]
fn diagnostics_published_before_the_didopen_was_read_are_lawful() {
    // On initialized, the stand-in publishes diagnostics labelled 0 for the
    // workspace's files and the documents scenario's, before it reads any
    // didOpen. LSP sets no rule for the version of a document the client
    // hasn't opened, and lspcheck may read them after it began writing the
    // didOpen, so D2 counts them without judging them, in both scenarios.
    let (r, _, _keep) = mutated(&["workspace-scan-diagnostics"], &[]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let d2 = detail(&r, "D2");
    let early = "with a version lspcheck hadn't sent that may predate the server's reading of the document's didOpen";
    assert!(d2.starts_with("PASS in the documents scenario: "), "{d2}");
    assert!(d2.contains(&format!("named a version lspcheck had sent; 2 {early}")), "{d2}");
    let mutation = &d2[d2.find("PASS in the mutation scenario: ").expect(&d2)..];
    assert!(mutation.contains(&format!("named a version lspcheck had sent; 1 {early}")), "{d2}");
}

/// The stand-in's mutation profile with a second seed document, other.lua,
/// and pushed diagnostics as its only recovery probe, held to `recovery`.
fn cross_file_profile(recovery: &str) -> (std::path::PathBuf, tempfile::TempDir) {
    mutation_variant(&[
        ("files = { \"main.lua\" = \"\"\"", "files = { \"other.lua\" = \"local x = (1)\\n\", \"main.lua\" = \"\"\""),
        ("[mutation]\n", "[mutation]\nfiles = [\"main.lua\", \"other.lua\"]\n"),
        (
            "[mutation.lexicon]",
            &format!("[mutation.recovery]\nprobes = [\"publishDiagnostics\"]\n{recovery}\n\n[mutation.lexicon]"),
        ),
    ])
}

#[test]
fn cross_file_diagnostics_that_recover_pass_m3() {
    // A mutation of one seed adds an Error to the other's diagnostics,
    // published again at its unchanged version 1, and the restoration
    // removes it. That publish describes the other seed's opened text but
    // not the changed one's, so it doesn't show the baseline unstable.
    let (path, _keep) = cross_file_profile("expect = \"baseline\"\nrecovery_timeout = \"10s\"");
    let (r, _, _keep) =
        mutated_with(&path, &["cross-file-diagnostics"], &["--mutation-cases", "2", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "pass");
    assert!(
        detail(&r, "M3").contains("probes: publishDiagnostics of main.lua, publishDiagnostics of other.lua;"),
        "{}",
        r.stdout
    );
}

#[test]
fn cross_file_diagnostics_that_never_recover_fail_m3() {
    // As above, but once a seed was unbalanced, the other keeps its Error
    // after the restoration. In case 0, other.lua's text never changed, so
    // its Error, labelled with version 1, may be a late baseline (ERROR).
    // Case 1 changes other.lua too, and main.lua's Error is labelled with
    // its restored version: with `expect = "baseline"`, that fails M3.
    let (path, _keep) = cross_file_profile("expect = \"baseline\"\nrecovery_timeout = \"2s\"");
    let (r, _, _keep) =
        mutated_with(&path, &["cross-file-errors-after-unbalanced"], &["--mutation-cases", "2", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "fail");
    assert!(
        detail(&r, "M3").contains(
            "case 1: publishDiagnostics of main.lua didn't return to its baseline within 2 s of the restoration"
        ),
        "{}",
        r.stdout
    );
}

#[test]
fn cross_file_errors_published_only_after_the_restoration_leave_m3_an_error() {
    // As above, but the stand-in publishes the other seed's diagnostics
    // again only once every document is back at its opened text: its Error
    // is read after the restoration began. The clean publish read before
    // the first mutation is older than the change to main.lua, so it
    // doesn't show other.lua recovered. other.lua's text is still the
    // opened one, so the Error, labelled with version 1, may be a late
    // baseline: M3 is ERROR, not PASS.
    let (path, _keep) = cross_file_profile("expect = \"baseline\"\nrecovery_timeout = \"2s\"");
    let faults = ["cross-file-errors-after-unbalanced", "cross-file-publishes-when-restored"];
    let (r, _, _keep) = mutated_with(&path, &faults, &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "error");
    assert!(detail(&r, "M3").contains(UNMUTATED_SEED_DIFFERS), "{}", r.stdout);
}

#[test]
fn a_late_baseline_of_an_unmutated_seed_leaves_m3_an_error() {
    // Once main.lua changes, the stand-in publishes other.lua, still at
    // version 1, with a Warning its baseline lacks, and keeps it: version
    // 1's analysis finishing late, which is lawful. It can't be told from
    // diagnostics that depend on main.lua and never recovered, so with
    // `expect = "baseline"` M3 is ERROR, not FAIL.
    let (path, _keep) = cross_file_profile("expect = \"baseline\"\nrecovery_timeout = \"2s\"");
    let (r, _, _keep) =
        mutated_with(&path, &["late-baseline-warning-elsewhere"], &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "error");
    assert!(detail(&r, "M3").contains(UNMUTATED_SEED_DIFFERS), "{}", r.stdout);
}

/// What M3 says of a seed document whose text never changed when its last
/// publish differs from its baseline.
const UNMUTATED_SEED_DIFFERS: &str = "case 0: publishDiagnostics of other.lua: the last publishDiagnostics labelled with \
                                      version 1 read within 2 s of the restoration describes the opened text but was \
                                      read after lspcheck began changing another seed document";

#[test]
fn a_seed_whose_diagnostics_are_never_published_again_passes_m3() {
    // The clean stand-in never publishes other.lua again after its didOpen.
    // That publish, read before the first mutation, is still its last word
    // by the end of recovery_timeout and equals its baseline, so it
    // recovers.
    let (path, _keep) = cross_file_profile("expect = \"baseline\"\nrecovery_timeout = \"2s\"");
    let (r, _, _keep) = mutated_with(&path, &[], &["--mutation-cases", "2", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M2", "pass");
    expect(&r, "M3", "pass");
    assert!(
        detail(&r, "M3").contains("probes: publishDiagnostics of main.lua, publishDiagnostics of other.lua;"),
        "{}",
        r.stdout
    );
}

#[test]
fn a_late_selection_reply_with_the_wrong_count_fails_d6() {
    // The stand-in answers one selectionRange with no entries, after it has
    // read 65 later versions of the document. The text the reply may describe
    // is then one lspcheck no longer keeps, so containment isn't judged, but
    // the entry count still is. The reply comes after the request's deadline
    // by construction (lspcheck sends the next version only after the wait),
    // so M2 fails too.
    let (r, _, _keep) = mutated(&["late-wrong-count"], &["--mutation-cases", "40", "--timeout", "2"]);
    assert!(r.server_stderr.contains("standin: answered the held selectionRange"), "{}", r.server_stderr);
    passes_except(&r, &[("D6", "fail"), ("M1", "pass"), ("M2", "fail"), ("M3", "pass")]);
    let d6 = detail(&r, "D6");
    assert!(d6.starts_with("FAIL in the mutation scenario: 1 selectionRange finding(s): case "), "{d6}");
    assert!(d6.contains(" or later: 0 entries for 1 positions"), "{d6}");
    assert!(d6.contains("1 reply(s) that may describe a version older than the 64 whose texts"), "{d6}");
    assert!(d6.contains("; PASS in the documents scenario: "), "{d6}");
    assert_eq!(result_row(&r, "D6")["causes"], serde_json::json!(["entry-count"]));
    assert!(detail(&r, "M2").starts_with("textDocument/selectionRange in case "), "{}", detail(&r, "M2"));
}

#[test]
fn d6_keeps_a_mutation_cause_its_detail_leaves_out() {
    // Every selection parent is inside its child, in both scenarios. The one
    // reply with the wrong count comes 65 versions later in the mutation
    // scenario, after more failures than the detail names, and the documents
    // scenario's verdict wins the tie: only the causes show it.
    let faults = ["late-wrong-count", "selection-parent-inside"];
    let (r, _, _keep) = mutated(&faults, &["--mutation-cases", "40", "--timeout", "2", "--only", "D6"]);
    assert!(r.server_stderr.contains("standin: answered the held selectionRange"), "{}", r.server_stderr);
    expect(&r, "D6", "fail");
    let d6 = detail(&r, "D6");
    assert!(d6.starts_with("FAIL in the documents scenario: "), "{d6}");
    assert!(d6.contains("; FAIL in the mutation scenario: "), "{d6}");
    assert!(!d6.contains("entries for"), "{d6}");
    assert_eq!(result_row(&r, "D6")["causes"], serde_json::json!(["entry-count", "parent-containment"]));
}

#[test]
fn a_delayed_selection_reply_about_a_later_shorter_text_is_lawful() {
    // The stand-in holds a selectionRange until a later change leaves its
    // position past the end of its line, then answers from that text. The
    // reply's parent ends at the shorter line's end: it contains the
    // position clamped against that text, though not against the text the
    // request was sent about. Only M2 fails, since the reply necessarily
    // comes after the request's deadline.
    let (r, _, _keep) = mutated(&["selection-from-later-text"], &["--timeout", "2"]);
    assert!(r.server_stderr.contains("standin: answered the held selectionRange"), "{}", r.server_stderr);
    passes_except(&r, &[("M1", "pass"), ("M2", "fail"), ("M3", "pass")]);
    assert!(detail(&r, "D6").contains("PASS in the mutation scenario: "), "{}", detail(&r, "D6"));
}

#[test]
fn a_publish_labelled_with_a_version_whose_text_is_gone_is_lawful() {
    // After 65 more versions, the stand-in publishes its first change's
    // diagnostics again, labelled with that change's version. lspcheck no
    // longer keeps that text, so D1 counts the positions without judging
    // them; it still knows the version was sent, so D2 passes.
    let (r, _, _keep) = mutated(&["old-version-diagnostics"], &["--mutation-cases", "40"]);
    assert!(r.server_stderr.contains("standin: published version 2 again at version 67"), "{}", r.server_stderr);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let d1 = detail(&r, "D1");
    assert!(
        d1.contains("that may refer to a version older than the 64 whose texts lspcheck keeps, not judged"),
        "{d1}"
    );
    assert!(detail(&r, "D2").contains("PASS in the mutation scenario: "), "{}", detail(&r, "D2"));
}

#[test]
fn method_not_found_for_an_advertised_request_about_a_mutated_document_fails_k1() {
    // The capabilities scenario asks about the clean seed, which the
    // stand-in answers; only the mutation scenario sees MethodNotFound.
    let (r, _, _keep) = mutated(&["method-not-found-while-unbalanced"], &[]);
    passes_except(&r, &[("K1", "fail"), ("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let k1 = detail(&r, "K1");
    assert!(
        k1.starts_with("FAIL in the mutation scenario: MethodNotFound (-32601) for ")
            && k1.contains(" advertised request(s) about the mutated documents: textDocument/hover in case 0"),
        "{k1}"
    );
    assert!(k1.contains("; PASS in the capabilities scenario: "), "{k1}");
    // The detail names only three examples. Every failing method survives
    // aggregation, including those seen only in later cases.
    let row = result_row(&r, "K1");
    assert_eq!(
        row["causes"],
        serde_json::json!([
            "textDocument/documentHighlight",
            "textDocument/documentSymbol",
            "textDocument/foldingRange",
            "textDocument/hover",
            "textDocument/selectionRange"
        ])
    );
    assert!(row["methods"].as_array().unwrap().iter().any(|m| m == "workspace/symbol"));
    // MethodNotFound is an answer: M2 counts it, and it fails nothing else.
    assert!(detail(&r, "M2").contains("errors by code: -32601 ×"), "{}", detail(&r, "M2"));
}

/// The stand-in's mutation profile with `recovery` as its
/// `[mutation.recovery]` section.
fn recovery_profile(recovery: &str) -> (std::path::PathBuf, tempfile::TempDir) {
    let fixture = std::fs::read_to_string(mutation_profile()).unwrap();
    profile(&format!("{fixture}\n[mutation.recovery]\n{recovery}\n"))
}

/// The probes the clean stand-in offers its mutation profile, as M3 lists them.
const STANDIN_PROBES: &str = "probes: textDocument/documentSymbol of main.lua, textDocument/foldingRange of main.lua, \
                              publishDiagnostics of main.lua; ";

#[test]
fn recovery_rejects_malformed_pushed_diagnostics() {
    for (fault, verdict) in
        [("malformed-recovery-diagnostics", "error"), ("malformed-baseline-diagnostics", "not-exercised")]
    {
        let (path, _keep) =
            recovery_profile("probes = [\"publishDiagnostics\"]\nno_errors = true\nrecovery_timeout = \"1s\"");
        let (r, _, _keep) = mutated_with(&path, &[fault], &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
        expect(&r, "M3", verdict);
        assert!(detail(&r, "M3").contains("malformed diagnostics"), "{}", r.stdout);
    }
}

#[test]
fn recovery_is_checked_when_generated_edits_restore_the_clean_text() {
    use lspcheck::mutation::{self, Config, Operator};
    let clean = "f()";
    let config = Config { steps: 2, operators: vec![Operator::UnbalanceBracket], ..Config::default() };
    let seed = (0..10000)
        .find(|&seed| {
            let plan = mutation::plan_case(seed, 0, &[clean.into()], &config);
            if plan.steps.len() != 2 {
                return false;
            }
            let mut text = clean.to_string();
            for m in &plan.steps[0].mutations {
                text = m.apply(&text);
            }
            if text.bytes().filter(|&b| b == b'(').count() == text.bytes().filter(|&b| b == b')').count() {
                return false;
            }
            for m in &plan.steps[1].mutations {
                text = m.apply(&text);
            }
            text == clean
        })
        .expect("a two-step bracket mutation returning to f()");
    let (path, _keep) = profile(&format!(
        "[workspace]\nfiles = {{ 'seed.txt' = 'f()' }}\n[mutation]\nfiles = ['seed.txt']\nlanguage_id = 'plaintext'\n\
         seed = {seed}\ncases = 1\nsteps = 2\noperators = ['unbalance-bracket']\nrequests_per_step = 1\nrequests = ['textDocument/documentSymbol']\n\
         [mutation.recovery]\nexpect = 'baseline'\nprobes = ['textDocument/documentSymbol']\nrecovery_timeout = '1s'\n"
    ));
    for (faults, verdict) in [(&[][..], "pass"), (&["stuck-after-unbalanced"][..], "fail")] {
        let (r, t, _keep) = mutated_with(&path, faults, &["--only", "M1,M2,M3"]);
        expect(&r, "M3", verdict);
        let sent = recorded_messages(&t.join("mutation.jsonl"), "out");
        let changes = sent.iter().filter(|m| m["method"] == "textDocument/didChange").count();
        assert_eq!(changes, 2, "{sent:?}");
    }
}

#[test]
fn the_clean_standin_recovers_as_the_profile_expects() {
    // The stated expectations hold for the clean stand-in: its answers return
    // to the baseline, and its pushed diagnostics have no Error after each
    // restoration.
    let (path, _keep) = recovery_profile("expect = \"baseline\"\nno_errors = true\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &[], &["--mutation-cases", "2"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let m3 = detail(&r, "M3");
    assert!(m3.starts_with("all 2 case(s) that reached their restoration recovered; ") && m3.contains(STANDIN_PROBES));
}

#[test]
fn answers_that_never_return_to_the_baseline_are_an_error_unless_the_profile_expects_them_to() {
    // Once unbalanced, the stand-in answers documentSymbol with [] forever.
    // Without a stated expectation that is lspcheck's bound, not a failure;
    // with `expect = "baseline"` the terminal probe's answer fails M3.
    let (path, _keep) = recovery_profile("recovery_timeout = \"1s\"");
    let (r, _, _keep) = mutated_with(&path, &["stuck-after-unbalanced"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "error")]);
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: textDocument/documentSymbol of main.lua not seen to recover within 1 s; lspcheck's bound, not a \
             protocol rule: set `[mutation.recovery].expect` if the answers are fixed (its terminal probe's answer \
             differs at result[*]: "
        ),
        "{m3}"
    );
    assert_eq!(r.status, 2, "{}", r.stdout);

    let (path, _keep) = recovery_profile("expect = \"baseline\"\nrecovery_timeout = \"1s\"");
    let (r, t, _keep) = mutated_with(&path, &["stuck-after-unbalanced"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "fail")]);
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: textDocument/documentSymbol of main.lua didn't return to its baseline within 1 s of the \
             restoration (mutation.recovery.recovery_timeout): its terminal probe's answer differs at result[*]: "
        ) && m3.contains(" in the baseline, nothing in the answer; lspcheck polled "),
        "{m3}"
    );
    // A POLICY failure fails the job only with --strict.
    assert_eq!(r.status, 0, "{}", r.stdout);
    // The terminal probe was written after the deadline, and answered.
    let sent = recorded_messages(&t.join("mutation.jsonl"), "out");
    let restored = sent.iter().rposition(|m| m["method"] == "textDocument/didChange").unwrap();
    let probes: Vec<&Value> =
        sent[restored..].iter().filter(|m| m["method"] == "textDocument/documentSymbol").collect();
    assert!(probes.len() >= 2, "{probes:?}");
}

#[test]
fn a_recovery_just_before_the_deadline_is_seen_by_the_terminal_probe() {
    // After the restoration, the stand-in answers the first documentSymbol
    // with [], 4 s late, as a server would that recovered while it worked on
    // a request it read before. lspcheck reads that answer only after the
    // 3 s recovery_timeout, so its next request, the terminal probe, is
    // written after the deadline and sees the baseline.
    let (path, _keep) = recovery_profile("expect = \"baseline\"\nrecovery_timeout = \"3s\"");
    for _ in 0..3 {
        let (r, t, _keep) = mutated_with(&path, &["recover-before-deadline"], &["--mutation-cases", "1"]);
        let Some(probes) = poll_then_terminal(&t.join("mutation.jsonl"), "textDocument/documentSymbol", 3000.0) else {
            continue;
        };
        assert_eq!(probes.len(), 2, "a poll, then the terminal probe: {probes:?}");
        passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
        let m3 = detail(&r, "M3");
        assert!(
            m3.contains(
                " s after the restoration (textDocument/documentSymbol of main.lua in case 0, seen by its terminal probe)"
            ),
            "{m3}"
        );
        return;
    }
    panic!("lspcheck never wrote its first recovery poll within the 3 s recovery_timeout in 3 runs");
}

/// When lspcheck began writing each `method` request after the last
/// restoration (ms), if the first began before `deadline_ms` after the
/// restoration and the second after it: a poll, then the terminal probe.
/// `None` when the first came after the deadline (a runner stalled for that
/// long), which tests something else; it panics if the second came before.
fn poll_then_terminal(transcript: &std::path::Path, method: &str, deadline_ms: f64) -> Option<Vec<f64>> {
    let sent = sent_at(transcript);
    let restored = sent.iter().rposition(|(_, m)| m["method"] == "textDocument/didChange").unwrap();
    let at = sent[restored].0;
    let probes: Vec<f64> = sent[restored..].iter().filter(|(_, m)| m["method"] == method).map(|(t, _)| *t).collect();
    if probes.first().is_none_or(|first| *first >= at + deadline_ms) {
        return None;
    }
    assert!(
        probes.len() >= 2 && probes[1] >= at + deadline_ms,
        "the terminal probe came before the deadline: {probes:?}"
    );
    Some(probes)
}

/// Each message lspcheck sent, with when it began writing it (ms).
fn sent_at(transcript: &std::path::Path) -> Vec<(f64, Value)> {
    let mut reader = FrameReader::default();
    let mut sent = Vec::new();
    for event in std::fs::read_to_string(transcript).unwrap().lines() {
        let event: Value = serde_json::from_str(event).unwrap();
        if event["dir"] != "out" {
            continue;
        }
        for chunk in reader.feed(event["data"].as_str().unwrap().as_bytes()) {
            if let Chunk::Frame { body, .. } = chunk
                && let Ok(m) = serde_json::from_slice(&body)
            {
                sent.push((event["t_ms"].as_f64().unwrap(), m));
            }
        }
    }
    sent
}

#[test]
fn a_recovered_answer_in_a_frame_lspcheck_skipped_is_an_error_not_a_failure() {
    // After the restoration, the stand-in answers the first documentSymbol
    // with [], and every later one, the baseline, in a frame past
    // --max-frame-mib. lspcheck can't see the recovery, so it can't fail it.
    let (path, _keep) = recovery_profile("expect = \"baseline\"\nrecovery_timeout = \"1s\"");
    let (r, _, _keep) = mutated_with(
        &path,
        &["recovery-in-skipped-frame"],
        &["--mutation-cases", "1", "--max-frame-mib", "1", "--timeout", "2", "--only", "M1,M2,M3"],
    );
    expect(&r, "M1", "pass");
    expect(&r, "M2", "error");
    expect(&r, "M3", "error");
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with("case 0: textDocument/documentSymbol of main.lua wasn't seen to recover within 1 s"),
        "{m3}"
    );
    assert_eq!(r.status, 2, "{}", r.stdout);
    // The case's own troubles are settled as the verdicts are: M2's replies
    // may be in the skipped frames, so its trouble is an error, never a
    // failure, in the main run and alone.
    assert_eq!(
        r.report["mutation"]["isolated"][0]["detail"],
        "reproduced: M2 ERROR in textDocument/documentSymbol; M3 ERROR in textDocument/documentSymbol of main.lua"
    );
}

#[test]
fn an_exit_during_the_terminal_probes_leaves_the_case_unjudged() {
    // After the restoration, the stand-in answers documentSymbol and
    // foldingRange with [], the first documentSymbol 4 s late, past the 3 s
    // recovery_timeout, so the next of each is its terminal probe. It answers
    // documentSymbol's and exits on reading foldingRange's. The case stopped
    // before it was done, so the difference documentSymbol's shows can't
    // fail M3; the exit is M1's.
    let (path, _keep) = recovery_profile(
        "expect = \"baseline\"\nprobes = [\"textDocument/documentSymbol\", \"textDocument/foldingRange\"]\n\
         recovery_timeout = \"3s\"",
    );
    for _ in 0..3 {
        let (r, t, _keep) =
            mutated_with(&path, &["exit-during-terminal-probes"], &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
        if poll_then_terminal(&t.join("mutation.jsonl"), "textDocument/documentSymbol", 3000.0).is_none() {
            continue;
        }
        expect(&r, "M1", "fail");
        expect(&r, "M3", "error");
        let m3 = detail(&r, "M3");
        assert!(
            m3.starts_with("case 0: textDocument/documentSymbol of main.lua: the server exited with ")
                && m3.contains(
                    " during the terminal probes of case 0, so this isn't a failure (its terminal probe's answer differs "
                ),
            "{m3}"
        );
        return;
    }
    panic!("lspcheck never wrote its first recovery poll within the 3 s recovery_timeout in 3 runs");
}

#[test]
fn a_pushed_baseline_with_a_publish_lspcheck_skipped_is_not_used() {
    // When the seed is opened, the stand-in publishes its diagnostics, then
    // again with a Warning added, in a frame past 2 MiB, and keeps the
    // Warning. Read in full, the two differ, so neither is a baseline; with
    // the second skipped (--max-frame-mib 1), lspcheck can't tell that they
    // do, so it mustn't take the first as the baseline and fail M3 when the
    // Warning stays after the restoration.
    let (path, _keep) =
        recovery_profile("expect = \"baseline\"\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"1s\"");
    for (max_frame, why) in [
        (
            "64",
            "publishDiagnostics of main.lua: the 2 publishDiagnostics labelled with version 1 before the first mutation differed",
        ),
        (
            "1",
            "publishDiagnostics of main.lua: lspcheck may have missed a publishDiagnostics before the first mutation, because ",
        ),
    ] {
        let (r, _, _keep) = mutated_with(
            &path,
            &["late-warning-in-skipped-frame"],
            &["--mutation-cases", "1", "--max-frame-mib", max_frame, "--only", "M1,M2,M3"],
        );
        expect(&r, "M1", "pass");
        expect(&r, "M3", "not-exercised");
        let m3 = detail(&r, "M3");
        assert!(m3.starts_with(&format!("no recovery probe had a stable baseline: {why}")), "{m3}");
    }
}

#[test]
fn baseline_publishes_that_differ_by_a_warning_leave_no_errors_judged() {
    // On reading the seed's didOpen, the stand-in publishes its diagnostics,
    // then again with a Warning added, and keeps the Warning: lspcheck reads
    // both before it writes the first mutation. Held only to no_errors, M3
    // asks whether the restored text has an Error, which the Warning says
    // nothing about, as for a late publish: the baseline is used, and M3
    // passes. With expect, the publishes must agree, so nothing changes:
    // pushed diagnostics have no stable baseline.
    let (path, _keep) =
        recovery_profile("no_errors = true\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &["second-baseline-warning"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let (path, _keep) = recovery_profile(
        "expect = \"baseline\"\nno_errors = true\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\"",
    );
    let (r, _, _keep) =
        mutated_with(&path, &["second-baseline-warning"], &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
    expect(&r, "M1", "pass");
    expect(&r, "M3", "not-exercised");
    assert_eq!(
        detail(&r, "M3"),
        "no recovery probe had a stable baseline: publishDiagnostics of main.lua: the 2 publishDiagnostics labelled \
         with version 1 before the first mutation differed"
    );
}

#[test]
fn a_late_baseline_publish_after_the_first_mutation_does_not_fail_m3() {
    // On reading the first didChange, before applying it, the stand-in
    // publishes the opened text's diagnostics, labelled with version 1, with
    // a Warning (or an Error) added, and keeps it. lspcheck reads that publish
    // only after writing the first mutation, so its baseline lacks it; the
    // publish shows the baseline wasn't stable, so the same diagnostics after
    // the restoration can't fail M3.
    for (fault, settings, why) in [
        (
            "late-baseline-warning",
            "expect = \"baseline\"",
            "case 0: publishDiagnostics of main.lua: a publishDiagnostics labelled with version 1 read after the \
             first mutation differed from the baseline (it differs at params.diagnostics[*]: ",
        ),
        // With expect, no_errors doesn't narrow the rule: a Warning that
        // differs still puts the baseline in doubt.
        (
            "late-baseline-warning",
            "expect = \"baseline\"\nno_errors = true",
            "case 0: publishDiagnostics of main.lua: a publishDiagnostics labelled with version 1 read after the \
             first mutation differed from the baseline (it differs at params.diagnostics[*]: ",
        ),
        (
            "late-baseline-error",
            "no_errors = true",
            "case 0: the profile and the server disagree before any mutation: mutation.recovery.no_errors says the \
             seed has no Error diagnostics, but publishDiagnostics of main.lua has ",
        ),
    ] {
        let (path, _keep) =
            recovery_profile(&format!("{settings}\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\""));
        let (r, _, _keep) = mutated_with(&path, &[fault], &["--mutation-cases", "1"]);
        passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "error")]);
        let m3 = detail(&r, "M3");
        assert!(m3.starts_with(why), "{fault}: {m3}");
        assert!(
            m3.contains("a publishDiagnostics labelled with version 1 read after the first mutation"),
            "{fault}: {m3}"
        );
    }
}

#[test]
fn a_late_baseline_publish_with_only_a_warning_leaves_no_errors_judged() {
    // As in a_late_baseline_publish_after_the_first_mutation_does_not_fail_m3,
    // the stand-in publishes the opened text's diagnostics with a Warning
    // added, labelled with version 1, after the first mutation, and keeps
    // the Warning. Held only to no_errors, M3 asks whether the restored text
    // has an Error, which a Warning says nothing about: it passes. One the
    // late publish could have held, in a frame lspcheck skipped, still makes
    // M3 an error.
    let (path, _keep) =
        recovery_profile("no_errors = true\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &["late-baseline-warning"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    let (r, _, _keep) = mutated_with(
        &path,
        &["late-baseline-in-skipped-frame"],
        &["--mutation-cases", "1", "--max-frame-mib", "1", "--only", "M1,M2,M3"],
    );
    expect(&r, "M3", "error");
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: publishDiagnostics of main.lua: lspcheck may have missed a publishDiagnostics labelled with \
             version 1 since the document was opened, because "
        ),
        "{m3}"
    );
}

#[test]
fn a_late_baseline_publish_lspcheck_skipped_does_not_fail_m3() {
    // As late-baseline-warning, but the late publish labelled with version 1,
    // sent on reading the first didChange, is in a frame past --max-frame-mib.
    // lspcheck skips it, so it can't tell the baseline wasn't stable, and the
    // Warning kept after the restoration mustn't fail M3.
    let (path, _keep) =
        recovery_profile("expect = \"baseline\"\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(
        &path,
        &["late-baseline-in-skipped-frame"],
        &["--mutation-cases", "1", "--max-frame-mib", "1", "--only", "M1,M2,M3"],
    );
    expect(&r, "M1", "pass");
    expect(&r, "M3", "error");
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: publishDiagnostics of main.lua: lspcheck may have missed a publishDiagnostics labelled with \
             version 1 since the document was opened, because "
        ),
        "{m3}"
    );
}

#[test]
fn an_error_diagnostic_after_the_restoration_fails_m3_when_the_seed_has_none() {
    // Once unbalanced, the stand-in adds an Error diagnostic to every publish.
    let (path, _keep) = recovery_profile("no_errors = true\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &["errors-after-unbalanced"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "fail")]);
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: publishDiagnostics of main.lua isn't free of Error diagnostics within 3 s of the restoration \
             (mutation.recovery.recovery_timeout): the last publishDiagnostics labelled with version "
        ) && m3.contains(", though mutation.recovery.no_errors says the seed has no Error diagnostics; lspcheck read all the server sent in those 3 s"),
        "{m3}"
    );
}

#[test]
fn a_lingering_warning_fails_m3_only_when_the_profile_expects_the_baseline() {
    // Once unbalanced, the stand-in adds a Warning to every publish: a
    // difference from the baseline, but not an Error.
    let (path, _keep) =
        recovery_profile("expect = \"baseline\"\nprobes = [\"publishDiagnostics\"]\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &["warning-after-unbalanced"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "fail")]);
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "case 0: publishDiagnostics of main.lua didn't return to its baseline within 3 s of the restoration \
             (mutation.recovery.recovery_timeout): the last publishDiagnostics labelled with version "
        ) && m3.contains(" differs at params.diagnostics[*]: nothing in the baseline, "),
        "{m3}"
    );
    let (path, _keep) = recovery_profile("no_errors = true\nrecovery_timeout = \"3s\"");
    let (r, _, _keep) = mutated_with(&path, &["warning-after-unbalanced"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
}

#[test]
fn a_seed_with_errors_contradicts_no_errors_before_any_mutation() {
    // The seed has an unmatched bracket, which the stand-in reports as an
    // Error at baseline. lspcheck can't tell whether the profile or the
    // server is wrong.
    let fixture = std::fs::read_to_string(mutation_profile()).unwrap();
    let unbalanced = fixture.replacen("print(add(1, 2)[1], greeting)", "print(add(1, 2)[1], greeting))", 1);
    assert_ne!(unbalanced, fixture);
    let (path, _keep) = profile(&format!("{unbalanced}\n[mutation.recovery]\nno_errors = true\n"));
    let (r, _, _keep) = mutated_with(&path, &[], &["--mutation-cases", "1", "--only", "M1,M2,M3"]);
    expect(&r, "M3", "error");
    let m3 = detail(&r, "M3");
    assert!(
        m3.starts_with(
            "the profile and the server disagree before any mutation: mutation.recovery.no_errors says the seed has \
             no Error diagnostics, but publishDiagnostics of main.lua has "
        ) && m3.contains(" at baseline"),
        "{m3}"
    );
}

#[test]
fn lawful_recoveries_and_variations_fail_nothing() {
    // Slow recovery, reworded messages, shuffled symbols with a changing
    // detail, and no diagnostics at all: each probe still recovers, judged
    // after its projection.
    for (fault, args, probes) in [
        ("slow-recovery", &["--mutation-cases", "2"][..], STANDIN_PROBES),
        ("reworded-diagnostics", &[][..], STANDIN_PROBES),
        ("shuffled-symbols", &[][..], STANDIN_PROBES),
        (
            "no-diagnostics",
            &[][..],
            "probes: textDocument/documentSymbol of main.lua, textDocument/foldingRange of main.lua; ",
        ),
    ] {
        let (r, _, _keep) = mutated(&[fault], args);
        let mut expected = vec![("M1", "pass"), ("M2", "pass"), ("M3", "pass")];
        if fault == "no-diagnostics" {
            // As in the default run: nothing to judge.
            expected.extend([("D2", "not-exercised"), ("D5", "not-exercised")]);
        }
        passes_except(&r, &expected);
        let m3 = detail(&r, "M3");
        assert!(m3.contains(probes), "{fault}: {m3}");
        if fault == "no-diagnostics" {
            assert!(
                m3.contains(
                    "publishDiagnostics of main.lua: no publishDiagnostics labelled with version 1 arrived before the \
                     first mutation"
                ),
                "{m3}"
            );
        }
    }
}

#[test]
fn a_probe_without_a_stable_baseline_isnt_used() {
    // The stand-in adds a symbol named by a counter to every documentSymbol
    // answer, so no two answers are equal and there is nothing to recover to.
    let (path, _keep) = recovery_profile("probes = [\"textDocument/documentSymbol\"]\nsettle_timeout = \"2s\"");
    let (r, _, _keep) = mutated_with(&path, &["unstable-symbols"], &["--mutation-cases", "1"]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "not-exercised")]);
    assert_eq!(
        detail(&r, "M3"),
        "no recovery probe had a stable baseline: textDocument/documentSymbol of main.lua: its answers didn't repeat \
         before settle_timeout ended"
    );
}

#[test]
fn mutation_openings_must_fit_the_byte_cap_before_any_are_sent() {
    let (path, keep) = profile("");
    let fixture = keep.path().join("fixture");
    std::fs::create_dir(&fixture).unwrap();
    let names: Vec<String> = (0..11).map(|i| format!("seed{i}.txt")).collect();
    for name in &names {
        std::fs::write(fixture.join(name), "\u{1}".repeat(1024 * 1024)).unwrap();
    }
    std::fs::write(
        &path,
        format!(
            "[workspace]\npath = 'fixture'\n[mutation]\nfiles = {names:?}\nlanguage_id = 'plaintext'\n\
             max_document_kib = 1024\nseed = 1\ncases = 1\n"
        ),
    )
    .unwrap();
    let (r, transcripts, _keep) = run_with_transcripts(
        &["--fault", "no-diagnostics"],
        &["--profile", path.to_str().unwrap(), "--mutate", "--only", "M1,M2,M3"],
    );
    expect(&r, "M1", "error");
    expect(&r, "M2", "error");
    expect(&r, "M3", "error");
    assert_eq!(r.report["mutation"]["cases_run"], 0);
    assert!(r.report["mutation"]["stopped"].as_str().unwrap().starts_with("opening the seed files would write "));
    let events = std::fs::read_to_string(transcripts.join("mutation.jsonl")).unwrap();
    let mut methods = Vec::new();
    let mut written = 0;
    let mut reader = FrameReader::default();
    for line in events.lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        if event["dir"] == "out" {
            let data = event["data"].as_str().unwrap();
            written += data.len();
            for chunk in reader.feed(data.as_bytes()) {
                if let Chunk::Frame { body, .. } = chunk {
                    let value: Value = serde_json::from_slice(&body).unwrap();
                    if let Some(method) = value["method"].as_str() {
                        methods.push(method.to_owned());
                    }
                }
            }
        }
    }
    assert!(!methods.iter().any(|method| method == "textDocument/didOpen"), "{methods:?}");
    assert!(methods.iter().any(|method| method == "shutdown"), "{methods:?}");
    assert!(written < lspcheck::checks::MUTATION_BYTES as usize);
}

#[cfg(unix)]
#[test]
fn an_end_of_output_lspcheck_couldnt_read_before_shutdown_makes_m1_an_error() {
    // The restoration of a 200 KiB document fills the pipe. Partway through
    // it the server stops reading, sends requests and closes stdout, so the
    // end of output is queued behind requests lspcheck can't answer before
    // shutdown. Unread, it is neither a pass nor a failure. Each answer
    // lspcheck can't write waits out its write deadline, so the session takes
    // over a minute; the run's deadline leaves no room to run the case again
    // alone (that needs twice the 5 min settle timeout), which keeps the test
    // inside the watchdog.
    let text = format!("hello (world) {}", "a".repeat(200 * 1024));
    let (path, _dir) = profile(&format!(
        "[workspace]\nfiles = {{ \"main.txt\" = \"{text}\" }}\n[document]\npath = 'main.txt'\n\
         language_id = 'plaintext'\n[mutation]\nseed = 20261111\ncases = 1\nsteps = 1\n\
         operators = ['unbalance-bracket']\nrequests_per_step = 1\nmax_document_kib = 1024\nrun_timeout = '60s'\n\
         [mutation.recovery]\nsettle_timeout = '5m'\n"
    ));
    let (r, _, _keep) = run_with_transcripts(
        &["--fault", "close-output-mid-restoration"],
        &["--profile", path.to_str().unwrap(), "--mutate", "--only", "M1,M2", "--timeout", "2", "--exit-timeout", "1"],
    );
    expect(&r, "M1", "error");
    let m1 = &r.report["results"].as_array().unwrap().iter().find(|v| v["id"] == "M1").unwrap()["detail"];
    assert!(m1.as_str().unwrap().contains("couldn't finish reading"), "{m1}");
    let isolated = &r.report["mutation"]["isolated"][0];
    assert_eq!((&isolated["case"], &isolated["reproduced"]), (&0.into(), &Value::Null), "{isolated}");
    assert!(isolated["detail"].as_str().unwrap().starts_with("not run: mutation.run_timeout left "), "{isolated}");
}

#[test]
fn mutation_early_initialize_errors_record_their_stop_reasons() {
    for (fault, expected) in [
        ("init-error", "initialize didn't succeed: the server refused to initialize"),
        ("no-capabilities", "initialize had no capabilities object (see L2)"),
        ("bad-encoding", "not judged: the server chose positionEncoding"),
    ] {
        let (r, _, _keep) = mutated(&[fault], &["--only", "M1,M2,M3"]);
        assert_eq!(r.report["mutation"]["cases_run"], 0);
        let stopped = r.report["mutation"]["stopped"].as_str().unwrap();
        assert!(stopped.starts_with(expected), "{fault}: {stopped}");
        for id in MUTATION_CHECKS {
            expect(&r, id, "error");
            let result = r.report["results"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
            assert_eq!(result["detail"], stopped);
        }
        assert_eq!(r.status, 2, "{}", r.stdout);
    }
}

#[test]
fn mutation_is_skipped_without_a_seed_file_or_document_changes() {
    // No profile: nothing to mutate.
    let r = run(&[], &["--mutate", "--only", "M1,M2,M3"]);
    for id in MUTATION_CHECKS {
        expect(&r, id, "skip");
    }
    assert_eq!(r.report["results"][0]["detail"], lspcheck::checks::NO_SEED_FILE);
    assert_eq!(r.report["mutation"], Value::Null);
    // A server that takes no changes.
    let (r, _, _keep) = mutated(&["no-change-sync"], &["--only", "M1,M2"]);
    expect(&r, "M1", "skip");
    expect(&r, "M2", "skip");
    assert_eq!(r.report["mutation"]["cases_run"], 0);
    assert_eq!(
        r.report["mutation"]["stopped"],
        "the server takes no document changes (textDocumentSync change is absent or 0)"
    );
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[cfg(unix)]
#[test]
fn profile_regression_symlink_roots_are_usage_errors_before_startup() {
    let (path, keep) = profile("");
    let target = keep.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, keep.path().join("fixture")).unwrap();
    for spelling in ["fixture", "fixture/", "fixture/."] {
        std::fs::write(&path, format!("[workspace]\npath = {spelling:?}\n")).unwrap();
        let transcripts = keep.path().join("t");
        let out = Command::new(LSPCHECK)
            .arg("--profile")
            .arg(&path)
            .arg("--transcripts")
            .arg(&transcripts)
            .args(["--only", "L2", "--", STANDIN])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{spelling}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("fixture") && error.contains("symbolic link"), "{error}");
        assert!(!transcripts.exists());
    }
}

#[test]
fn profile_regression_stream_names_are_usage_errors_before_startup() {
    for name in ["missing.txt:payload", "dir:stream/file.txt", "a/NUL.txt", "a/file.", "a/file "] {
        let (path, keep) = profile(&format!("[workspace]\nfiles = {{ {name:?} = \"x\" }}\n"));
        let transcripts = keep.path().join("t");
        let out = Command::new(LSPCHECK)
            .arg("--profile")
            .arg(&path)
            .arg("--transcripts")
            .arg(&transcripts)
            .args(["--only", "L2", "--", STANDIN])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{name}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("workspace.files") && error.contains(name), "{error}");
        assert!(!transcripts.exists());
    }
}

#[test]
fn profile_regression_binary_fixtures_and_empty_directories_replay() {
    let (path, keep) = profile("[workspace]\npath = \"fixture\"\n");
    let fixture = keep.path().join("fixture");
    std::fs::create_dir_all(fixture.join("assets")).unwrap();
    std::fs::create_dir_all(fixture.join("cache/empty")).unwrap();
    std::fs::write(fixture.join("assets/payload.bin"), [255]).unwrap();
    std::fs::write(
        fixture.join("standin.toml"),
        "require = \"assets/payload.bin\"\nrequire_directory = \"cache/empty\"\n",
    )
    .unwrap();
    let transcripts = keep.path().join("t");
    let server = [STANDIN, "--fault", "needs-workspace-file"];
    let r =
        run_command_in(&["--profile", path.to_str().unwrap(), "--only", "L2,L6"], &server, None, transcripts.clone());
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let transcript = transcripts.join("lifecycle.jsonl");
    let stdout = replays_alike(&transcript, "needs-workspace-file");
    assert!(stdout.contains("result -> result"), "{stdout}");
    let recording = std::fs::read_to_string(&transcript).unwrap();
    let workspace: Value = recording
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["workspace"].is_string())
        .unwrap();
    assert_eq!(workspace["files"]["assets/payload.bin"], serde_json::json!({"encoding": "base64", "data": "/w=="}));
    assert!(workspace["directories"].as_array().unwrap().contains(&Value::String("cache/empty".into())));
}

#[cfg(unix)]
#[test]
fn profile_regression_executable_fixture_permissions_replay() {
    use std::os::unix::fs::PermissionsExt;

    // A server may require executable project helpers before initializing.
    // Recreating their bytes alone must not change initialization's result.
    let (path, keep) = profile("[workspace]\npath = \"fixture\"\nfiles = { \"settings.txt\" = \"override\" }\n");
    let fixture = keep.path().join("fixture");
    std::fs::create_dir_all(fixture.join("bin")).unwrap();
    std::fs::create_dir_all(fixture.join("cache/empty")).unwrap();
    std::fs::write(fixture.join("payload.bin"), [255]).unwrap();
    std::fs::write(fixture.join("settings.txt"), "original").unwrap();
    let helper = fixture.join("bin/helper");
    std::fs::write(&helper, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        fixture.join("standin.toml"),
        "require_executable = \"bin/helper\"\nrequire = \"payload.bin\"\nrequire_directory = \"cache/empty\"\n",
    )
    .unwrap();
    let transcripts = keep.path().join("t");
    let server = [STANDIN, "--fault", "needs-workspace-file"];
    let r =
        run_command_in(&["--profile", path.to_str().unwrap(), "--only", "L2,L6"], &server, None, transcripts.clone());
    expect(&r, "L2", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
    for recording in ["lifecycle.jsonl", "lifecycle.replay.jsonl"] {
        let stdout = replays_alike(&transcripts.join(recording), "needs-workspace-file");
        assert!(stdout.contains("result -> result"), "{stdout}");
    }
}

#[test]
fn profile_case_collisions_are_usage_errors_before_startup() {
    let (path, keep) = profile("");
    let fixture = keep.path().join("fixture");
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    std::fs::write(fixture.join("src/Settings.json"), "original").unwrap();
    for name in ["src/settings.json", "SRC/other.json", "SRC", "src/SETTINGS.JSON/child.txt"] {
        std::fs::write(&path, format!("[workspace]\npath = \"fixture\"\nfiles = {{ {name:?} = \"override\" }}\n"))
            .unwrap();
        let transcripts = keep.path().join("t");
        let out = Command::new(LSPCHECK)
            .arg("--profile")
            .arg(&path)
            .arg("--transcripts")
            .arg(&transcripts)
            .args(["--only", "L2", "--", STANDIN])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{name}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("src/Settings.json") && error.contains(name) && error.contains("ASCII case"), "{error}");
        assert!(!transcripts.exists());
    }
}

#[test]
fn profile_case_collisions_in_recordings_are_usage_errors() {
    for (files, directories, left, right) in [
        (
            serde_json::json!({"Settings.json": "one", "settings.json": "two"}),
            serde_json::json!([]),
            "Settings.json",
            "settings.json",
        ),
        (serde_json::json!({"src/file.txt": "one"}), serde_json::json!(["SRC/empty"]), "src/file.txt", "SRC/empty"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let transcript = dir.path().join("recording.jsonl");
        std::fs::write(
            &transcript,
            serde_json::json!({"dir": "meta", "workspace": root, "files": files, "directories": directories})
                .to_string(),
        )
        .unwrap();
        let out = replay(&transcript, &[], &[STANDIN]);
        assert_eq!(out.status.code(), Some(2));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains(left) && error.contains(right) && error.contains("ASCII case"), "{error}");
        assert!(!root.exists());
    }
}

#[test]
fn profile_case_exact_fixture_overrides_record_once_and_replay() {
    let (path, keep) = profile(
        "[workspace]\npath = \"fixture\"\nfiles = { \"Settings.json\" = \"new top\", \"src/Settings.json\" = \"new nested\" }\n",
    );
    let fixture = keep.path().join("fixture");
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    for name in ["Settings.json", "src/Settings.json"] {
        std::fs::write(fixture.join(name), "old").unwrap();
    }
    std::fs::write(fixture.join("standin.toml"), "require = \"Settings.json\"\nrequire = \"src/Settings.json\"\n")
        .unwrap();
    let transcripts = keep.path().join("t");
    let server = [STANDIN, "--fault", "needs-workspace-file"];
    let r =
        run_command_in(&["--profile", path.to_str().unwrap(), "--only", "L2,L6"], &server, None, transcripts.clone());
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let transcript = transcripts.join("lifecycle.jsonl");
    let recording = std::fs::read_to_string(&transcript).unwrap();
    let workspace: Value = recording
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["workspace"].is_string())
        .unwrap();
    let files = workspace["files"].as_object().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files["Settings.json"], "new top");
    assert_eq!(files["src/Settings.json"], "new nested");
    replays_alike(&transcript, "needs-workspace-file");
}

#[cfg(unix)]
#[test]
fn profile_readonly_fixture_override_starts_server_and_replays() {
    use std::os::unix::fs::PermissionsExt;

    let manifest = "require = \"settings.json\"\nrequire = \"src/settings.json\"\n";
    let (path, keep) = profile(&format!(
        "[workspace]\npath = \"fixture\"\nfiles = {{ \"standin.toml\" = {}, \"settings.json\" = \"new top\", \"src/settings.json\" = \"new nested\", \"added.txt\" = \"fresh\" }}\n",
        serde_json::to_string(manifest).unwrap(),
    ));
    let fixture = keep.path().join("fixture");
    std::fs::create_dir_all(fixture.join("src")).unwrap();
    for (name, text) in [
        ("standin.toml", "require = \"missing-payload\"\n"),
        ("settings.json", "original top"),
        ("src/settings.json", "original nested"),
    ] {
        let source = fixture.join(name);
        std::fs::write(&source, text).unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o444)).unwrap();
    }
    let transcripts = keep.path().join("t");
    let server = [STANDIN, "--fault", "needs-workspace-file"];
    let r =
        run_command_in(&["--profile", path.to_str().unwrap(), "--only", "L2,L6"], &server, None, transcripts.clone());
    expect(&r, "L2", "pass");
    assert_eq!(r.status, 0, "{}", r.stdout);
    let transcript = transcripts.join("lifecycle.jsonl");
    let recording = std::fs::read_to_string(&transcript).unwrap();
    let workspace: Value = recording
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["workspace"].is_string())
        .unwrap();
    for (name, text) in [("standin.toml", manifest), ("settings.json", "new top"), ("src/settings.json", "new nested")]
    {
        assert_eq!(workspace["files"][name], text);
        assert_eq!(workspace["file_modes"][name], workspace["file_modes"]["added.txt"]);
        assert_eq!(std::fs::metadata(fixture.join(name)).unwrap().permissions().mode() & 0o777, 0o444);
    }
    replays_alike(&transcript, "needs-workspace-file");
}

// --- client capabilities ----------------------------------------------------

/// A profile whose `[client.capabilities]` holds `table`.
fn capabilities_profile(table: &str) -> (std::path::PathBuf, tempfile::TempDir) {
    profile(&format!("[client.capabilities]\n{table}"))
}

const UTF16_ONLY: &str = "general.positionEncodings = [\"utf-16\"]\n";
const SNIPPETS: &str = "textDocument.completion.completionItem.snippetSupport = true\n";

#[test]
fn profile_offer_fails_l2_for_an_unoffered_encoding() {
    // UTF-8 is in lspcheck's own offer, so choosing it is lawful.
    let r = fault("utf8-even-unoffered");
    only_fails(&r, &[]);
    assert_eq!(r.status, 0, "{}", r.stdout);

    let (path, _keep) = capabilities_profile(UTF16_ONLY);
    let r = with_profile(&["utf8-even-unoffered"], &path);
    let unjudged = [("D1", "error"), ("D2", "error"), ("D3", "error"), ("D5", "error"), ("D6", "error")];
    passes_except(&r, &[&[("L2", "fail"), ("K1", "error")][..], &unjudged].concat());
    assert!(r.stdout.contains(r#"positionEncoding "utf-8" is not one of the offered ["utf-16"]"#), "{}", r.stdout);
    assert!(r.stdout.contains("which lspcheck didn't offer (see L2)"), "{}", r.stdout);
}

#[test]
fn profile_offer_changes_the_negotiated_encoding() {
    // The stand-in miscounts only under UTF-8, which this offer leaves out.
    let (path, _keep) = capabilities_profile(UTF16_ONLY);
    let r = with_profile(&["utf16-positions-as-utf8"], &path);
    only_fails(&r, &[]);
    assert!(r.stdout.contains(r#"the profile offered ["utf-16"]"#), "{}", r.stdout);
}

#[test]
fn profile_offer_without_utf16_is_lawful() {
    // The stand-in chooses UTF-16 whatever is offered, and may.
    let (path, _keep) = capabilities_profile("general.positionEncodings = [\"utf-8\"]\n");
    let r = with_profile(&[], &path);
    only_fails(&r, &[]);
    assert!(r.stdout.contains(r#"wasn't in the offer ["utf-8"], but clients always support UTF-16"#), "{}", r.stdout);
}

#[test]
fn profile_capabilities_reach_the_server_k1() {
    let r = fault("snippet-completion-not-found");
    only_fails(&r, &[]);
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let r = with_profile(&["snippet-completion-not-found"], &path);
    only_fails(&r, &["K1"]);
    assert!(
        r.stdout.contains("MethodNotFound (-32601) for 3 advertised request(s): textDocument/completion at"),
        "{}",
        r.stdout
    );
}

#[test]
fn profile_capability_dependent_reply_is_lawful() {
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let r = with_profile(&["snippet-completion"], &path);
    only_fails(&r, &[]);
    // K1 asked for completions, which only this profile's capabilities draw.
    assert!(r.stdout.contains("13 request(s) for 7 advertised method(s) were answered"), "{}", r.stdout);
}

#[test]
fn profile_progress_off_fails_nothing() {
    let (path, _keep) = capabilities_profile("window.workDoneProgress = false\n");
    let r = with_profile(&["progress-if-advertised"], &path);
    // With no request from the server, J7 has nothing to judge.
    passes_except(&r, &[("J7", "not-exercised")]);
    assert_eq!(r.status, 0, "{}", r.stdout);
}

#[test]
fn profile_capabilities_uncover_a_server_request_k2() {
    let r = fault("show-document-if-advertised");
    only_fails(&r, &[]);
    let (path, _keep) = capabilities_profile("window.showDocument.support = true\n");
    let r = with_profile(&["show-document-if-advertised"], &path);
    only_fails(&r, &["K2"]);
    assert!(r.stdout.contains("window/showDocument"), "{}", r.stdout);
}

#[test]
fn profile_capabilities_reach_every_initialize() {
    // The mutation profile, so the mutation scenario runs, and a fault that
    // makes it isolate case 0, so its rerun does too.
    let mutation = std::fs::read_to_string(mutation_profile()).unwrap();
    let (path, _keep) = profile(&format!("{mutation}\n[client.capabilities]\n{SNIPPETS}"));
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    let server = [STANDIN, "--fault", "exit-on-unbalanced"];
    run_command_in(&["--profile", path.to_str().unwrap(), "--mutate"], &server, None, t.clone());
    let mut seen = BTreeMap::new();
    for entry in std::fs::read_dir(&t).unwrap() {
        let file = entry.unwrap().path();
        let scenario = file.file_stem().unwrap().to_str().unwrap().to_string();
        let initializes = sent_initializes(&file);
        for params in &initializes {
            let caps = &params["capabilities"];
            let snippets = &caps["textDocument"]["completion"]["completionItem"]["snippetSupport"];
            assert_eq!(snippets, &Value::Bool(true), "{scenario}: {caps}");
            // lspcheck's own capabilities stay, and each scenario's additions.
            assert_eq!(caps["window"]["workDoneProgress"], true, "{scenario}: {caps}");
            let k1 = scenario == "capabilities" || scenario.starts_with("mutation");
            assert_eq!(caps["textDocument"].get("callHierarchy").is_some(), k1, "{scenario}: {caps}");
            let documents = k1 || scenario == "documents";
            assert_eq!(caps["textDocument"].get("inlayHint").is_some(), documents, "{scenario}: {caps}");
        }
        seen.insert(scenario, initializes.len());
    }
    // Each scenario's, L3's second and the isolated rerun's.
    assert_eq!(seen.len(), lspcheck::checks::SCENARIOS.len() + 1, "{seen:?}");
    assert!(seen.values().all(|&n| n >= 1), "{seen:?}");
    assert_eq!((seen["after-initialize"], seen["pre-initialize"], seen["mutation-case-0"]), (2, 1, 1), "{seen:?}");
}

#[test]
fn replay_resends_profile_capabilities() {
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let (r, t, _keep_t) = run_with_transcripts(&[], &["--profile", path.to_str().unwrap(), "--only", "L2"]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let recorded = sent_initializes(&t.join("lifecycle.jsonl"));
    assert_eq!(recorded[0]["capabilities"]["textDocument"]["completion"]["completionItem"]["snippetSupport"], true);
    let out = replay(&t.join("lifecycle.jsonl"), &[], &[STANDIN]);
    assert_eq!(out.status.code().unwrap_or(-1), 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(sent_initializes(&t.join("lifecycle.replay.jsonl")), recorded);
}

#[test]
fn unknown_capability_key_warns_on_stderr_and_runs() {
    let (path, _keep) = capabilities_profile("general.positionEncoding = \"utf-8\"\nexperimental.x = 1\n");
    let (r, t, _keep_t) = run_with_transcripts(&[], &["--profile", path.to_str().unwrap()]);
    only_fails(&r, &[]);
    assert_eq!(
        r.stderr,
        "lspcheck: warning: client.capabilities.general.positionEncoding isn't an LSP 3.17 client capability \
         (sent anyway)\n"
    );
    let sent = sent_initializes(&t.join("lifecycle.jsonl"));
    assert_eq!(sent[0]["capabilities"]["general"]["positionEncoding"], "utf-8");
}

#[test]
fn a_warning_lspcheck_cant_write_stops_nothing() {
    let (path, _keep) = capabilities_profile("general.positionEncoding = \"utf-8\"\n");
    // A pipe nothing reads, so writing the warning fails.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = Command::new(LSPCHECK)
        .arg("--profile")
        .arg(&path)
        .args(["--only", "L6", "--", STANDIN])
        .stderr(writer)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains("PASS  L6"), "{stdout}");
}

/// Lets the server register foldingRange dynamically, so withdraw it.
const DYNAMIC_FOLDING: &str = "textDocument.foldingRange.dynamicRegistration = true\n";

/// What K1 says of a foldingRange MethodNotFound it doesn't judge, because
/// of the server's registration activity for it.
const FOLDING_EXCUSED: &str = "not judged, because the server had sent client/registerCapability or \
                               client/unregisterCapability for the method before answering MethodNotFound, so it \
                               may have withdrawn it: textDocument/foldingRange";

#[test]
fn k1_doesnt_judge_a_method_the_server_withdrew() {
    let (path, _keep) = capabilities_profile(DYNAMIC_FOLDING);
    let r = with_profile(&["withdraw-folding"], &path);
    only_fails(&r, &[]);
    assert!(r.stdout.contains(FOLDING_EXCUSED), "{}", r.stdout);
    let row = result_row(&r, "K1");
    assert!(row.get("causes").is_none());
    assert!(!row["methods"].as_array().unwrap().iter().any(|m| m == "textDocument/foldingRange"));
}

#[test]
fn k1_doesnt_judge_a_method_whose_replacement_registration_was_withdrawn_too() {
    let (path, _keep) = capabilities_profile(DYNAMIC_FOLDING);
    let r = with_profile(&["withdraw-folding-cycle"], &path);
    only_fails(&r, &[]);
    assert!(r.stdout.contains(FOLDING_EXCUSED), "{}", r.stdout);
}

#[test]
fn k1_doesnt_judge_a_method_registered_again_only_for_other_documents() {
    let (path, _keep) = capabilities_profile(DYNAMIC_FOLDING);
    let r = with_profile(&["withdraw-folding-elsewhere"], &path);
    only_fails(&r, &[]);
    assert!(r.stdout.contains(FOLDING_EXCUSED), "{}", r.stdout);
}

#[test]
fn k1_doesnt_judge_a_method_whose_withdrawal_may_be_in_a_skipped_frame() {
    let (path, _keep) = capabilities_profile(DYNAMIC_FOLDING);
    let r = run(
        &["--fault", "withdraw-folding-in-big-frame"],
        &["--profile", path.to_str().unwrap(), "--only", "K1", "--max-frame-mib", "1"],
    );
    expect(&r, "K1", "not-exercised");
    assert_eq!(result_row(&r, "K1")["methods"], serde_json::json!([]));
    let detail = detail(&r, "K1");
    assert!(
        detail.contains(
            "not judged, because the client lets the server register the method dynamically, and a withdrawal may \
             have been in output lspcheck didn't see between the initialize answer and the MethodNotFound (a "
        ) && detail.ends_with("wasn't checked): textDocument/foldingRange"),
        "{detail}"
    );
}

#[test]
fn k1_fails_a_method_with_an_id_in_its_options_and_no_registration() {
    let (path, _keep) = capabilities_profile("textDocument.hover.dynamicRegistration = true\n");
    let r = with_profile(&["hover-id-not-found"], &path);
    only_fails(&r, &["K1"]);
    let detail = detail(&r, "K1");
    assert!(
        detail.starts_with("MethodNotFound (-32601) for 3 advertised request(s): textDocument/hover at "),
        "{detail}"
    );
    assert!(!detail.contains("not judged"), "{detail}");
}

#[test]
fn k1_fails_a_method_withdrawn_only_after_its_method_not_found() {
    let (path, _keep) = capabilities_profile(DYNAMIC_FOLDING);
    let r = with_profile(&["withdraw-folding-late"], &path);
    only_fails(&r, &["K1"]);
    assert!(
        r.stdout.contains("MethodNotFound (-32601) for 1 advertised request(s): textDocument/foldingRange"),
        "{}",
        r.stdout
    );
}

/// Lets the server register semantic tokens dynamically, with what every
/// scenario's semanticTokens capability must hold.
const DYNAMIC_TOKENS: &str = "textDocument.semanticTokens = { dynamicRegistration = true, requests = {}, \
                              tokenTypes = [], tokenModifiers = [], formats = [\"relative\"] }\n";

#[test]
fn k1_doesnt_judge_semantic_tokens_withdrawn_under_their_registration_method() {
    let (path, _keep) = capabilities_profile(DYNAMIC_TOKENS);
    let r = with_profile(&["withdraw-semantic-tokens"], &path);
    only_fails(&r, &[]);
    expect(&r, "K1", "pass");
    assert!(
        r.stdout.contains(
            "not judged, because the server had sent client/registerCapability or client/unregisterCapability for \
             the method before answering MethodNotFound, so it may have withdrawn it: \
             textDocument/semanticTokens/full, textDocument/semanticTokens/range"
        ),
        "{}",
        r.stdout
    );
}

/// The stand-in's mutation profile with [`DYNAMIC_FOLDING`].
fn mutation_profile_with_dynamic_folding() -> (std::path::PathBuf, tempfile::TempDir) {
    let base = std::fs::read_to_string(mutation_profile()).unwrap();
    profile(&format!("{base}\n[client.capabilities]\n{DYNAMIC_FOLDING}"))
}

#[test]
fn mutation_k1_doesnt_judge_a_method_the_server_withdrew() {
    let (path, _keep) = mutation_profile_with_dynamic_folding();
    let (r, _, _keep_t) = mutated_with(&path, &["withdraw-folding"], &[]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    assert!(detail(&r, "K1").contains(&format!("N/E in the mutation scenario: {FOLDING_EXCUSED} (")), "{}", r.stdout);
}

#[test]
fn mutation_k1_doesnt_judge_a_method_registered_again_only_for_other_documents() {
    let (path, _keep) = mutation_profile_with_dynamic_folding();
    let (r, _, _keep_t) = mutated_with(&path, &["withdraw-folding-elsewhere"], &[]);
    passes_except(&r, &[("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    assert!(detail(&r, "K1").contains(&format!("N/E in the mutation scenario: {FOLDING_EXCUSED} (")), "{}", r.stdout);
}

#[test]
fn mutation_k1_fails_a_method_withdrawn_only_after_its_method_not_found() {
    let (path, _keep) = mutation_profile_with_dynamic_folding();
    let (r, _, _keep_t) = mutated_with(&path, &["withdraw-folding-late"], &[]);
    passes_except(&r, &[("K1", "fail"), ("M1", "pass"), ("M2", "pass"), ("M3", "pass")]);
    assert!(
        r.stdout.contains(
            "FAIL in the mutation scenario: MethodNotFound (-32601) for 1 advertised request(s) about the mutated \
             documents: textDocument/foldingRange in the baseline"
        ),
        "{}",
        r.stdout
    );
}

#[test]
fn mutation_k1_isnt_inconclusive_over_missed_output_when_every_method_not_found_was_excused() {
    // foldingRange is all K1 asks, every MethodNotFound for it follows a
    // withdrawal lspcheck read, and a frame lspcheck skips comes at shutdown:
    // a MethodNotFound hidden there would be excused too.
    let (path, _keep) = mutation_profile_with_dynamic_folding();
    let (r, _, _keep_t) =
        mutated_with(&path, &["withdraw-folding-then-big-log"], &["--max-frame-mib", "1", "--only", "K1"]);
    expect(&r, "K1", "not-exercised");
    assert!(detail(&r, "K1").contains(&format!("N/E in the mutation scenario: {FOLDING_EXCUSED} (")), "{}", r.stdout);
}

#[test]
fn removing_a_capability_the_server_stalls_on_lets_k1_pass() {
    let r = run(&["--fault", "ignore-initialize-with-moniker"], &["--only", "K1"]);
    expect(&r, "K1", "error");

    let (path, _keep) = profile("[client]\nremove_capabilities = [\"textDocument.moniker\"]\n");
    let r = with_profile(&["ignore-initialize-with-moniker"], &path);
    only_fails(&r, &[]);
    expect(&r, "K1", "pass");
}

#[test]
fn profile_remove_capabilities_reach_every_initialize() {
    let mutation = std::fs::read_to_string(mutation_profile()).unwrap();
    let (path, _keep) = profile(&format!(
        "{mutation}\n[client]\nremove_capabilities = [\"textDocument.moniker\", \"general.positionEncodings\"]\n"
    ));
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("t");
    let server = [STANDIN, "--fault", "exit-on-unbalanced"];
    run_command_in(&["--profile", path.to_str().unwrap(), "--mutate"], &server, None, t.clone());
    let mut n = 0;
    for entry in std::fs::read_dir(&t).unwrap() {
        let file = entry.unwrap().path();
        for params in sent_initializes(&file) {
            let caps = &params["capabilities"];
            assert!(caps["textDocument"].get("moniker").is_none(), "{}: {caps}", file.display());
            // The rest stays, and an object that lost its last key is empty.
            assert_eq!(caps["general"], serde_json::json!({}), "{}", file.display());
            assert_eq!(caps["window"]["workDoneProgress"], true, "{}: {caps}", file.display());
            assert!(caps["textDocument"]["hover"].is_object(), "{}: {caps}", file.display());
            n += 1;
        }
    }
    assert_eq!(n, lspcheck::checks::SCENARIOS.len() + 2, "{n}");
}

#[test]
fn profile_removing_workspace_folders_sends_none() {
    let (path, _keep) = profile("[client]\nremove_capabilities = [\"workspace.workspaceFolders\"]\n");
    let (r, t, _keep_t) = run_with_transcripts(&[], &["--profile", path.to_str().unwrap()]);
    only_fails(&r, &[]);
    let mut n = 0;
    for entry in std::fs::read_dir(&t).unwrap() {
        let file = entry.unwrap().path();
        for params in sent_initializes(&file) {
            assert!(params["capabilities"]["workspace"].get("workspaceFolders").is_none(), "{}", file.display());
            assert!(params.get("workspaceFolders").is_none(), "{}: {params}", file.display());
            assert!(params["rootUri"].is_string(), "{}: {params}", file.display());
            n += 1;
        }
    }
    assert_eq!(n, lspcheck::checks::SCENARIOS.len(), "{n}");
}

#[test]
fn profile_without_workspace_folders_sends_none() {
    let (path, _keep) = capabilities_profile("workspace.workspaceFolders = false\n");
    let (r, t, _keep_t) = run_with_transcripts(&[], &["--profile", path.to_str().unwrap()]);
    only_fails(&r, &[]);
    let mut n = 0;
    for entry in std::fs::read_dir(&t).unwrap() {
        let file = entry.unwrap().path();
        for params in sent_initializes(&file) {
            assert_eq!(params["capabilities"]["workspace"]["workspaceFolders"], false, "{}", file.display());
            assert!(params.get("workspaceFolders").is_none(), "{}: {params}", file.display());
            assert!(params["rootUri"].is_string(), "{}: {params}", file.display());
            n += 1;
        }
    }
    // Every scenario's but mutation's, which needs --mutate, and L3's second.
    assert_eq!(n, lspcheck::checks::SCENARIOS.len(), "{n}");
    // lspcheck's own capabilities send the folder.
    let (_, t, _keep_t) = run_with_transcripts(&[], &["--only", "L2"]);
    assert!(sent_initializes(&t.join("lifecycle.jsonl"))[0]["workspaceFolders"].is_array());
}

#[test]
fn profile_offer_fails_l2_for_an_unoffered_encoding_in_another_scenario() {
    // UTF-8 is in lspcheck's own offer, so choosing it is lawful.
    let r = fault("utf8-unoffered-with-inlay-hints");
    only_fails(&r, &[]);

    // The lifecycle scenario's initialize gets UTF-16, the others' UTF-8.
    let (path, _keep) = capabilities_profile(UTF16_ONLY);
    let unjudged = [("D1", "error"), ("D2", "error"), ("D3", "error"), ("D5", "error"), ("D6", "error")];
    let expected = [&[("L2", "fail"), ("K1", "error")][..], &unjudged].concat();
    let r = with_profile(&["utf8-unoffered-with-inlay-hints"], &path);
    passes_except(&r, &expected);
    let both =
        r#"in the documents and capabilities scenarios, positionEncoding "utf-8" is not one of the offered ["utf-16"]"#;
    assert!(r.stdout.contains(both), "{}", r.stdout);
    // Wanted alone, L2 still sees every scenario's initialize, and links
    // the transcript of the first scenario that saw the violation.
    let (r, t, _keep_t) = run_with_transcripts(
        &["--fault", "utf8-unoffered-with-inlay-hints"],
        &["--profile", path.to_str().unwrap(), "--only", "L2"],
    );
    expect(&r, "L2", "fail");
    assert!(r.stdout.contains(both), "{}", r.stdout);
    let link = format!("transcript: {}", t.join("documents.jsonl").display());
    assert!(r.stdout.contains(&link), "{}", r.stdout);
    assert_eq!(r.report["results"][0]["scenario"], "documents", "{}", r.stdout);
}

#[test]
fn l2_is_inconclusive_when_another_scenarios_initialize_answer_was_skipped() {
    // The documents and capabilities scenarios' answers, with an unoffered
    // utf-8, are over the inspection limit, so lspcheck never sees them.
    let (path, _keep) = capabilities_profile(UTF16_ONLY);
    let r = run(
        &["--fault", "big-utf8-reply-with-inlay-hints"],
        &["--profile", path.to_str().unwrap(), "--only", "L2", "--max-frame-mib", "1"],
    );
    expect(&r, "L2", "error");
    let detail = detail(&r, "L2");
    assert!(
        detail.starts_with(
            "inconclusive, because a first initialize got no result lspcheck saw, and it may have been in output \
             lspcheck didn't see: in the documents scenario, a "
        ) && detail.contains("; in the capabilities scenario, a "),
        "{detail}"
    );
    assert_eq!(r.report["results"][0]["scenario"], "documents", "{}", r.stdout);
}

#[cfg(unix)]
#[test]
fn l2_fails_another_scenarios_initialize_answer_read_after_its_wait_ended() {
    // The documents and capabilities scenarios' initialize is answered, with
    // an unoffered utf-8, only once lspcheck stops the server; the answer is
    // still read, and judged.
    let (path, _keep) = capabilities_profile(UTF16_ONLY);
    let r = run(
        &["--fault", "utf8-answer-on-sigterm-with-inlay-hints"],
        &["--profile", path.to_str().unwrap(), "--only", "L2", "--startup-timeout", "3"],
    );
    expect(&r, "L2", "fail");
    let detail = detail(&r, "L2");
    assert!(
        detail.contains(
            "positionEncoding \"utf-8\" is not one of the offered [\"utf-16\"], in an initialize result read after \
             --startup-timeout ran out"
        ),
        "{detail}"
    );
    assert_eq!(r.report["results"][0]["scenario"], "documents", "{}", r.stdout);
}

// --- compare ----------------------------------------------------------------

/// Saves two reports to temporary JSON files and runs `lspcheck compare`.
fn compare_reports(baseline: &Value, current: &Value, extra: &[&str]) -> (i32, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let before = dir.path().join("before.json");
    let after = dir.path().join("after.json");
    std::fs::write(&before, serde_json::to_vec(baseline).unwrap()).unwrap();
    std::fs::write(&after, serde_json::to_vec(current).unwrap()).unwrap();
    let mut cmd = Command::new(LSPCHECK);
    cmd.arg("compare").args(extra).arg(&before).arg(&after);
    let out = output_with_watchdog(&mut cmd);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn compare_row<'a>(out: &'a str, label: &str) -> &'a str {
    out.lines()
        .find(|line| line.split_whitespace().next() == Some(label))
        .unwrap_or_else(|| panic!("no {label} row in:\n{out}"))
}

#[test]
fn compare_worked_example_shows_regression_fix_and_warning() {
    let baseline = run(&["--fault", "reinitialize"], &["--only", "J2,L3,L4"]);
    let current = run(&["--fault", "reply-twice"], &["--only", "J2,L3,L4"]);
    assert_eq!(baseline.status, 0);
    assert_eq!(current.status, 1);
    expect(&baseline, "J2", "pass");
    expect(&baseline, "L3", "fail");
    expect(&current, "J2", "fail");
    expect(&current, "L3", "pass");
    expect(&current, "L4", "pass");

    let (status, out, err) = compare_reports(&baseline.report, &current.report, &[]);
    assert_eq!(status, 1, "{out}\n{err}");
    let regression = compare_row(&out, "REGRESSION");
    assert!(regression.contains("J2") && regression.contains("MUST") && regression.contains("PASS -> FAIL"), "{out}");
    assert!(regression.contains("duplicate-reply"), "{out}");
    let fixed = compare_row(&out, "FIXED");
    assert!(fixed.contains("L3") && fixed.contains("POLICY") && fixed.contains("FAIL -> PASS"), "{out}");
    assert!(out.contains("1 regression, 1 fixed, 1 unchanged"), "{out}");
    assert!(!out.contains("L4"), "{out}");
    assert!(err.to_lowercase().contains("warning") && err.contains("server command differs"), "{err}");
    for private in [STANDIN, "--fault", "reinitialize", "reply-twice"] {
        assert!(!out.contains(private) && !err.contains(private), "{private} leaked:\n{out}\n{err}");
    }
}

#[test]
fn compare_detects_new_causes_in_already_failing_checks() {
    let args = ["--only", "J2,J5,K2"];
    let before =
        run(&["--fault", "reply-twice", "--fault", "no-jsonrpc-field", "--fault", "hover-contents-number"], &args);
    let after =
        run(&["--fault", "reply-unsent-id", "--fault", "string-error-code", "--fault", "bad-message-type"], &args);
    for id in ["J2", "J5", "K2"] {
        expect(&before, id, "fail");
        expect(&after, id, "fail");
    }
    let dir = tempfile::tempdir().unwrap();
    let json = dir.path().join("changes.json");
    let md = dir.path().join("changes.md");
    let (status, out, err) = compare_reports(
        &before.report,
        &after.report,
        &["--json", json.to_str().unwrap(), "--markdown", md.to_str().unwrap()],
    );
    assert_eq!(status, 1, "{out}\n{err}");
    assert!(out.contains("3 new failures"), "{out}");
    let doc: Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    let summary = std::fs::read_to_string(md).unwrap();
    for (index, (id, old, new)) in [
        ("J2", "duplicate-reply", "unsent-id"),
        ("J5", "jsonrpc", "error-code"),
        ("K2", "result:textDocument/hover", "notification:window/logMessage"),
    ]
    .into_iter()
    .enumerate()
    {
        let row = &doc["results"][index];
        assert_eq!(row["id"], id);
        assert_eq!(row["change"], "new-failure");
        assert_eq!(before.report["results"][index]["causes"], serde_json::json!([old]));
        assert_eq!(row["new_causes"], serde_json::json!([new]));
        assert!(out.contains(new) && summary.contains(new), "{out}\n{summary}");
    }
    for private in ["lspcheck-unsent-", STANDIN, "bad-message-type"] {
        assert!(!out.contains(private) && !summary.contains(private) && !doc.to_string().contains(private));
    }
}

#[test]
fn compare_checks_all_causes_even_when_the_first_was_known() {
    let args = ["--only", "J2"];
    let one = run(&["--fault", "reply-unsent-id"], &args);
    let both = run(&["--fault", "reply-unsent-id", "--fault", "reply-twice"], &args);
    let (status, out, _) = compare_reports(&one.report, &both.report, &["--strict"]);
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("duplicate-reply") && !out.contains("unsent-id"), "{out}");
    assert_eq!(both.report["results"][0]["causes"], serde_json::json!(["duplicate-reply", "unsent-id"]));
    let (status, out, _) = compare_reports(&both.report, &one.report, &["--strict"]);
    assert_eq!(status, 0);
    assert_eq!(out, "1 known failure\n");
}

#[test]
fn compare_f1_includes_problems_beyond_the_first_in_each_scenario() {
    let before = run(&["--fault", "stdout-banner"], &["--only", "F1"]);
    let after = run(
        &["--fault", "stdout-banner", "--fault", "bad-bodies", "--fault", "header-only-on-exit"],
        &["--only", "F1"],
    );
    assert_eq!(
        result_row(&after, "F1")["causes"],
        serde_json::json!(["invalid-json", "stray-bytes", "truncated-body"])
    );
    let compact = serde_json::from_str(&portable(&before.report).0).unwrap();
    for reference in [&before.report, &compact] {
        let (status, out, err) = compare_reports(reference, &after.report, &[]);
        assert_eq!(status, 1, "{out}\n{err}");
        assert!(out.contains("(new: invalid-json, truncated-body)"), "{out}");
        assert!(!out.contains("standin starting"), "{out}");
    }
    assert_eq!(compare_reports(&after.report, &before.report, &["--strict"]).0, 0);
}

#[test]
fn compare_exit_checks_distinguish_wrong_status_from_still_running() {
    for id in ["L6", "L7"] {
        new_probe_failure(id, "exit-status", "ignore-exit", "still-running", 0);
    }
}

#[test]
fn compare_r4_catches_a_different_unanswered_id() {
    new_probe_failure("R4", "exit-on-string-id", "mangles-odd-ids", "non-ascii-string", 0);
}

#[test]
fn compare_j4_catches_a_newly_broken_plain_request() {
    new_probe_failure("J4", "string-error-code", "wrong-unknown-error", "plain:wrong-response", 1);
}

#[test]
fn compare_l5_catches_a_missing_reply_after_a_wrong_one() {
    new_probe_failure("L5", "post-shutdown-results", "crash-after-shutdown", "unanswered", 0);
}

#[test]
fn compare_r1_catches_an_exit_after_a_wrong_response() {
    new_probe_failure("R1", "parse-error-wrong-code", "dies-on-bad-json", "server-exit", 0);
}

#[test]
fn compare_r2_catches_an_exit_after_accepting_invalid_params() {
    new_probe_failure("R2", "accepts-wrong-params", "dies-on-wrong-params", "params:server-exit", 0);
}

#[test]
fn compare_l1_catches_a_new_reply_to_a_notification() {
    new_probe_failure("L1", "no-pre-init-error", "reply-to-pre-init-notification", "notification-reply", 0);
}

#[test]
fn compare_catches_another_method_with_invalid_positions() {
    for (id, old, new, method) in [
        ("D1", "mislabelled-diagnostics", "ignore-changes", SYMBOLS),
        ("D3", "mislabelled-diagnostics", "ignore-changes", SYMBOLS),
        ("D5", "crlf-two-breaks", "no-lone-cr", "textDocument/foldingRange"),
    ] {
        let before = run(&["--fault", old], &["--only", id]);
        let after = run(&["--fault", new], &["--only", id]);
        for r in [&before, &after] {
            expect(r, id, "fail");
        }
        for (a, b, expected) in [(&before, &after, 1), (&after, &before, 0)] {
            let compact = serde_json::from_str(&portable(&a.report).0).unwrap();
            for reference in [&a.report, &compact] {
                let (status, out, err) = compare_reports(reference, &b.report, &[]);
                assert_eq!(status, expected, "{id}: {out}\n{err}");
                if expected == 1 {
                    assert!(compare_row(&out, "NEW").contains(&format!("(new: {method})")), "{out}");
                } else {
                    assert_eq!(out, "1 known failure\n");
                }
            }
        }
    }
}

#[test]
fn compare_d6_catches_a_new_parent_containment_failure() {
    new_probe_failure("D6", "selection-short", "selection-parent-inside", "parent-containment", 1);
}

fn new_probe_failure(id: &str, old: &str, new: &str, cause: &str, default_status: i32) {
    let before = run(&["--fault", old], &["--only", id]);
    let after = run(&["--fault", new], &["--only", id]);
    expect(&before, id, "fail");
    expect(&after, id, "fail");
    let compact = serde_json::from_str(&portable(&before.report).0).unwrap();
    for reference in [&before.report, &compact] {
        for (flags, expected) in [(&["--strict"][..], 1), (&[][..], default_status)] {
            let (status, out, err) = compare_reports(reference, &after.report, flags);
            assert_eq!(status, expected, "{id}: {out}\n{err}");
            assert!(compare_row(&out, "NEW").contains(&format!("(new: {cause})")), "{out}");
        }
        let (status, out, err) = compare_reports(reference, &before.report, &["--strict"]);
        assert_eq!(status, 0, "{out}\n{err}");
        assert_eq!(out, "1 known failure\n");
    }
}

#[test]
fn compare_k1_catches_another_broken_method_even_when_the_first_is_still_broken() {
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let args = ["--only", "K1", "--profile", path.to_str().unwrap()];
    let before = run(&["--fault", "advertises-unimplemented", "--fault", "snippet-completion"], &args);
    let after = run(&["--fault", "advertises-unimplemented", "--fault", "snippet-completion-not-found"], &args);
    for r in [&before, &after] {
        expect(r, "K1", "fail");
    }
    let compact = serde_json::from_str(&portable(&before.report).0).unwrap();
    for reference in [&before.report, &compact] {
        let (status, out, err) = compare_reports(reference, &after.report, &[]);
        assert_eq!(status, 1, "{out}\n{err}");
        let change = compare_row(&out, "NEW");
        assert!(change.contains("K1") && change.contains("new: textDocument/completion)"), "{out}");
        assert!(!out.contains("documentColor"), "{out}");
    }
    // Three completion positions are one method. The reverse comparison introduces no new cause.
    assert_eq!(
        after.report["results"][0]["causes"],
        serde_json::json!(["textDocument/completion", "textDocument/documentColor"])
    );
    let (status, out, _) = compare_reports(&after.report, &before.report, &["--strict"]);
    assert_eq!(status, 0, "{out}");
    assert_eq!(out, "1 known failure\n");
}

#[test]
fn compare_k1_shows_changes_in_method_coverage_without_failing_the_job() {
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let args = ["--only", "K1", "--profile", path.to_str().unwrap()];
    let with = run(&["--fault", "snippet-completion"], &args);
    let without = run(&[], &args);
    for r in [&with, &without] {
        expect(r, "K1", "pass");
    }
    for (prior, current, direction) in [(&with, &without, "lost"), (&without, &with, "gained")] {
        let compact = serde_json::from_str(&portable(&prior.report).0).unwrap();
        for reference in [&prior.report, &compact] {
            let dir = tempfile::tempdir().unwrap();
            let json = dir.path().join("comparison.json");
            let md = dir.path().join("summary.md");
            let (status, out, err) = compare_reports(
                reference,
                &current.report,
                &["--strict", "--json", json.to_str().unwrap(), "--markdown", md.to_str().unwrap()],
            );
            assert_eq!(status, 0, "{out}\n{err}");
            let summary = std::fs::read_to_string(md).unwrap();
            for text in [&out, &summary] {
                assert!(
                    text.contains("K1") && text.contains(&format!("{direction} coverage: textDocument/completion")),
                    "{text}"
                );
            }
            let doc: Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
            assert_eq!(doc["incomplete"], false);
            assert!(doc.get("require_k1_coverage").is_none());
            assert_eq!(doc["results"][0]["change"], "changed");
            assert_eq!(
                doc["results"][0][format!("{direction}_methods")],
                serde_json::json!(["textDocument/completion"])
            );
        }
    }
}

#[test]
fn compare_can_require_k1_to_keep_judging_each_baseline_method() {
    let (path, _keep) = capabilities_profile(SNIPPETS);
    let args = ["--only", "K1", "--profile", path.to_str().unwrap()];
    let with = run(&["--fault", "snippet-completion"], &args);
    let without = run(&[], &args);
    for r in [&with, &without] {
        expect(r, "K1", "pass");
    }
    let compact = serde_json::from_str(&portable(&with.report).0).unwrap();
    for reference in [&with.report, &compact] {
        let dir = tempfile::tempdir().unwrap();
        let json = dir.path().join("comparison.json");
        let md = dir.path().join("summary.md");
        let (status, out, err) = compare_reports(
            reference,
            &without.report,
            &["--require-k1-coverage", "--json", json.to_str().unwrap(), "--markdown", md.to_str().unwrap()],
        );
        assert_eq!(status, 2, "{out}\n{err}");
        assert!(out.contains("INCOMPLETE") && out.contains("PASS -> PASS"), "{out}\n{err}");
        let summary = std::fs::read_to_string(md).unwrap();
        assert!(summary.contains("**Exit 2**") && summary.contains("Coverage is incomplete"), "{summary}");
        for text in [out, summary] {
            assert!(text.contains("lost coverage: textDocument/completion"), "{text}");
        }
        let doc: Value = serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
        assert_eq!(doc["require_k1_coverage"], true);
        assert_eq!(doc["incomplete"], true);
        assert_eq!(doc["incomplete_runs"], serde_json::json!([{"side":"current","reason":"lost-k1-methods"}]));
        assert_eq!(doc["results"][0]["change"], "changed");
        assert_eq!(doc["results"][0]["lost_methods"], serde_json::json!(["textDocument/completion"]));
        assert_eq!(compare_reports(reference, &with.report, &["--require-k1-coverage"]).0, 0);
    }
    let flags = ["--require-k1-coverage", "--strict"];
    assert_eq!(compare_reports(&without.report, &with.report, &flags).0, 0);
    assert_eq!(compare_reports(&with.report, &without.report, &flags).0, 2);
}

#[test]
fn compare_k1_does_not_claim_a_fix_when_the_broken_method_disappears() {
    let args = ["--only", "K1"];
    let before = run(&["--fault", "advertises-unimplemented"], &args);
    let gone = run(&[], &args);
    let fixed = run(&["--fault", "capability-other-error"], &args);
    let (status, out, err) = compare_reports(&before.report, &gone.report, &["--strict"]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert!(!out.contains("FIXED") && out.contains("lost coverage: textDocument/documentColor"), "{out}");
    let (status, out, err) = compare_reports(&before.report, &fixed.report, &["--strict"]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert!(out.contains("FIXED") && !out.contains("lost coverage"), "{out}");
}

#[test]
fn compare_k1_does_not_treat_an_ordinary_answer_as_a_mutation_fix() {
    let (path, _keep) = mutation_variant(&[
        ("cases = 4", "cases = 1"),
        ("steps = 2", "steps = 1"),
        ("requests_per_step = 2", "requests_per_step = 1\nrequests = [\"textDocument/hover\"]"),
    ]);
    let args = ["--only", "K1", "--timeout", "2"];
    let before = mutated_with(&path, &["method-not-found-while-unbalanced"], &args).0;
    let after = mutated_with(&path, &["ignore-while-unbalanced"], &args).0;
    expect(&before, "K1", "fail");
    expect(&after, "K1", "pass");
    assert_eq!(result_row(&before, "K1")["mutation_failure"], true);
    assert!(result_row(&after, "K1").get("mutation_failure").is_none());
    let compact = serde_json::from_str(&portable(&before.report).0).unwrap();
    for reference in [&before.report, &compact] {
        let (status, out, err) = compare_reports(reference, &after.report, &["--strict"]);
        assert_eq!(status, 0, "{out}\n{err}");
        assert!(out.contains("CHANGED") && out.contains("could not verify a fix"), "{out}");
    }
}

#[test]
fn compare_k1_accepts_older_baselines_without_claiming_a_fix() {
    let args = ["--only", "K1"];
    let before = run(&["--fault", "advertises-unimplemented"], &args);
    let after = run(&[], &args);
    let compact = serde_json::from_str(&portable(&before.report).0).unwrap();
    for mut reference in [before.report, compact] {
        let row = reference["results"][0].as_object_mut().unwrap();
        row.remove("methods");
        row.remove("causes");
        let (status, out, err) = compare_reports(&reference, &after.report, &[]);
        assert_eq!(status, 0, "{out}\n{err}");
        assert!(out.contains("CHANGED") && !out.contains("FIXED"), "{out}");
        assert!(err.contains("only one run recorded"), "{err}");
    }
}

#[test]
fn compare_known_failure_exits_zero_even_with_strict() {
    let failing = run(&["--fault", "reply-twice"], &["--only", "J2,L3,L4"]);
    expect(&failing, "J2", "fail");
    let (status, out, err) = compare_reports(&failing.report, &failing.report, &["--strict"]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert!(out.to_lowercase().contains("known"), "{out}");
    for label in ["REGRESSION", "NEW FAILURE", "FIXED", "ERROR"] {
        assert!(!out.contains(label), "{label} in:\n{out}");
    }
}

#[test]
fn compare_rejects_bad_input_without_partial_results_or_private_values() {
    let baseline = serde_json::json!({
        "schema": "lspcheck-report-v1", "lspcheck": "0.8.0",
        "server": ["private-server"], "profile": "private-profile",
        "results": [
            {"id":"AA12", "basis":"POLICY", "verdict":"pass"},
            {"id":"B1", "basis":"MUST", "verdict":"pass"}
        ]
    });
    let mut current = baseline.clone();
    current["results"][0]["verdict"] = "fail".into();
    assert_eq!(compare_reports(&baseline, &current, &[]).0, 0);
    assert_eq!(compare_reports(&baseline, &current, &["--strict"]).0, 1);
    let dir = tempfile::tempdir().unwrap();
    let json = dir.path().join("diff.json");
    let markdown = dir.path().join("diff.md");
    for basis in ["private-basis", "SHOULD"] {
        current["results"][1]["basis"] = basis.into();
        let (status, out, err) = compare_reports(
            &baseline,
            &current,
            &["--strict", "--json", json.to_str().unwrap(), "--markdown", markdown.to_str().unwrap()],
        );
        assert_eq!(status, 2, "{out}\n{err}");
        assert!(out.is_empty(), "{out}");
        assert!(!json.exists() && !markdown.exists());
        assert!(err.contains("lspcheck compare") && !err.contains("private"), "{err}");
    }
}

#[test]
fn compare_interrupted_last_mutation_case_in_both_directions() {
    let profile = mutation_profile();
    let args = ["--profile", profile.as_str(), "--mutate", "--only", "F1", "--mutation-cases", "1"];
    let clean = run(&[], &args);
    let interrupted = run(&["--fault", "exit-on-unbalanced"], &args);
    assert_eq!((clean.status, interrupted.status), (0, 0));
    expect(&clean, "F1", "pass");
    expect(&interrupted, "F1", "pass");
    for key in ["format", "seed", "cases", "cases_run"] {
        assert_eq!(clean.report["mutation"][key], interrupted.report["mutation"][key], "{key}");
    }
    for key in ["cases", "cases_run"] {
        assert_eq!(clean.report["mutation"][key], 1, "{key}");
    }
    assert!(clean.report["mutation"]["stopped"].is_null());
    let reason = interrupted.report["mutation"]["stopped"].as_str().expect("interrupted run has stopped");
    assert!(!reason.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("reference.json");
    let output = dir.path().join("baseline.json");
    std::fs::write(&input, serde_json::to_vec(&interrupted.report).unwrap()).unwrap();
    let refused = run_baseline(&input, &output);
    assert_eq!(refused.status.code(), Some(2));
    assert!(!output.exists() && refused.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&refused.stderr).contains(reason));

    let compact = serde_json::from_str(&portable(&clean.report).0).unwrap();
    for (baseline, current) in
        [(&interrupted.report, &clean.report), (&clean.report, &interrupted.report), (&compact, &interrupted.report)]
    {
        let (status, out, err) = compare_reports(baseline, current, &[]);
        assert_eq!(status, 2, "{out}\n{err}");
        assert!(out.to_lowercase().contains("incomplete"), "{out}");
        assert!(!out.contains(reason) && !err.contains(reason), "stop reason leaked:\n{out}\n{err}");
    }
}

#[test]
fn compare_writes_both_formats_without_changing_the_terminal_or_leaking_details() {
    let dir = tempfile::tempdir().unwrap();
    let json = dir.path().join("comparison.json");
    let markdown = dir.path().join("summary.md");
    let baseline = serde_json::json!({
        "schema":"lspcheck-report-v1", "lspcheck":"private-version",
        "results":[
            {"id":"J2","basis":"MUST","verdict":"pass"},
            {"id":"L3","basis":"POLICY","verdict":"fail"},
            {"id":"L4","basis":"MUST","verdict":"pass"}
        ]
    });
    let mut current = baseline.clone();
    current["server"] = serde_json::json!(["server", "private-argument"]);
    current["profile"] = "private-path".into();
    current["results"][0]["verdict"] = "fail".into();
    current["results"][0]["detail"] = "private-detail | @someone".into();
    current["results"][1]["verdict"] = "pass".into();
    let plain = compare_reports(&baseline, &current, &["--strict"]);
    let with_files = compare_reports(
        &baseline,
        &current,
        &["--strict", "--json", json.to_str().unwrap(), "--markdown", markdown.to_str().unwrap()],
    );
    assert_eq!(with_files, plain);
    assert_eq!(with_files.0, 1);
    let text = std::fs::read_to_string(json).unwrap();
    let summary = std::fs::read_to_string(markdown).unwrap();
    assert!(!text.contains("private") && !summary.contains("private"));
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({
            "schema":"lspcheck-comparison-v1", "strict":true, "status":1, "incomplete":false,
            "warnings":["server","profile"], "incomplete_runs":[],
            "counts":{"regression":1,"fixed":1,"unchanged":1},
            "results":[
                {"id":"J2","basis":"MUST","before":"pass","after":"fail","change":"regression"},
                {"id":"L3","basis":"POLICY","before":"fail","after":"pass","change":"fixed"},
                {"id":"L4","basis":"MUST","before":"pass","after":"pass","change":"unchanged"}
            ]
        })
    );
    assert!(summary.contains("1 regression, 1 fixed, 1 unchanged"));
    assert!(summary.contains("server command differs") && summary.contains("profile differs"));
    assert!(summary.contains("| J2 | MUST | PASS | FAIL | regression |"));
    assert!(summary.contains("| L3 | POLICY | FAIL | PASS | fixed |"));
    assert!(!summary.contains("L4"));
}

#[test]
fn compare_refuses_to_overwrite_inputs_or_other_reports() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.json");
    let alias = dir.path().join("alias.md");
    let data =
        r#"{"schema":"lspcheck-report-v1","lspcheck":"1","results":[{"id":"A1","basis":"MUST","verdict":"pass"}]}"#;
    std::fs::write(&path, data).unwrap();
    std::fs::hard_link(&path, &alias).unwrap();
    for (flag, output) in [("--json", &path), ("--markdown", &alias), ("--json", &dir.path().join("missing/out"))] {
        let mut cmd = Command::new(LSPCHECK);
        cmd.arg("compare").arg(&path).arg(&path).arg(flag).arg(output);
        let out = output_with_watchdog(&mut cmd);
        assert_eq!(out.status.code(), Some(2));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(flag) && !err.contains(&*dir.path().to_string_lossy()), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
    }
    let same = dir.path().join("same");
    let mut cmd = Command::new(LSPCHECK);
    cmd.arg("compare").arg(&path).arg(&path).arg("--json").arg(&same).arg("--markdown").arg(&same);
    assert_eq!(output_with_watchdog(&mut cmd).status.code(), Some(2));
    assert!(!same.exists());
}

// --- compare inputs ---------------------------------------------------------

/// Unlike run_command, leave the request timeout to the profile when no flag is given.
fn l4_run(profile: &std::path::Path, extra: &[&str]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.json");
    let mut cmd = Command::new(LSPCHECK);
    cmd.args(["--profile", profile.to_str().unwrap(), "--only", "L4"])
        .args(extra)
        .args(["--startup-timeout", "5", "--exit-timeout", "2", "--json"])
        .arg(&report)
        .arg("--")
        .arg(STANDIN);
    let out = output_with_watchdog(&mut cmd);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap()
}

#[test]
fn compare_inputs_uses_the_effective_timeout_and_keeps_profile_values_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.toml");
    let write = |server: &str| {
        std::fs::write(
            &path,
            format!(
                "{server}[client]\ninitialization_options = {{ arbitrary_setting = \"private-setting\" }}\n\
                 [allow]\ndescendants = [\"private-daemon\"]\n"
            ),
        )
        .unwrap();
    };
    write("");
    let cli = l4_run(&path, &["--timeout", "5"]);
    write("[server]\nrequest_timeout = \"5s\"\n");
    let toml = l4_run(&path, &[]);
    for report in [&cli, &toml] {
        assert_eq!(report["inputs"]["format"], 1);
        assert_eq!(report["inputs"]["request_timeout_ms"].as_u64(), Some(5000));
        let inputs = report["inputs"].to_string();
        for private in ["private-setting", "arbitrary_setting", "private-daemon"] {
            assert!(!inputs.contains(private), "{private} leaked into {inputs}");
        }
    }
    let (status, out, err) = compare_reports(&cli, &toml, &[]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert!(err.trim().is_empty(), "{err}");

    write("[server]\nrequest_timeout = \"6s\"\n");
    let changed = l4_run(&path, &[]);
    for extra in [&[][..], &["--strict"][..]] {
        let (status, out, err) = compare_reports(&cli, &changed, extra);
        assert_eq!(status, 0, "{out}\n{err}");
        assert!(err.contains("request_timeout_ms"), "{err}");
    }
}

#[test]
fn compare_inputs_records_the_effective_mutation_plan_without_seed_data() {
    let (r, _, _keep) = mutated(&[], &["--mutation-cases", "1", "--only", "F1"]);
    assert_eq!(r.status, 0, "{}", r.stdout);
    let inputs = &r.report["inputs"];
    assert_eq!(inputs["format"], 1);
    assert_eq!(inputs["request_timeout_ms"].as_u64(), Some(5000));
    let mutation = &inputs["mutation"];
    assert_eq!(mutation["steps"], 2);
    assert_eq!(mutation["operators"], serde_json::json!(["unbalance-bracket"]));
    assert_eq!(mutation["requests"], serde_json::json!(lspcheck::capabilities::methods()));
    assert_eq!(mutation["settle_timeout_ms"].as_u64(), Some(5000));
    assert_eq!(mutation["recovery_timeout_ms"].as_u64(), Some(10000));
    let text = inputs.to_string();
    let profile = mutation_profile();
    for private in [profile.as_str(), "main.lua", "héllo", "greeting", "brackets, strings", "lexicon", "line_comments"]
    {
        assert!(!text.contains(private), "{private} leaked into {text}");
    }
}

#[test]
fn compare_inputs_warns_when_mutation_steps_change_in_place() {
    // Push diagnostics are observed independently of the request sequence.
    let probes = r#"["publishDiagnostics", "textDocument/foldingRange", "textDocument/documentSymbol"]"#;
    let reordered = r#"["textDocument/foldingRange", "textDocument/documentSymbol", "publishDiagnostics"]"#;
    let base = std::fs::read_to_string(mutation_profile()).unwrap();
    let text = format!("{base}\n[mutation.recovery]\nprobes = {probes}\n");
    let (path, _keep) = profile(&text);
    let args = ["--mutation-cases", "1", "--only", "F1"];
    let (before, _, _before_keep) = mutated_with(&path, &[], &args);
    let text = text.replace("steps = 2", "steps = 1").replace(probes, reordered);
    std::fs::write(&path, text).unwrap();
    let (after, _, _after_keep) = mutated_with(&path, &[], &args);
    assert_eq!((before.status, after.status), (0, 0));
    assert_eq!(before.report["inputs"]["mutation"]["probes"], serde_json::from_str::<Value>(reordered).unwrap());
    for extra in [&[][..], &["--strict"][..]] {
        let (status, out, err) = compare_reports(&before.report, &after.report, extra);
        assert_eq!(status, 0, "{out}\n{err}");
        assert!(err.contains("mutation.steps") && !err.contains("probes"), "{err}");
    }
}

// --- portable baselines -----------------------------------------------------

fn run_baseline(reference: &std::path::Path, output: &std::path::Path) -> std::process::Output {
    let mut cmd = Command::new(LSPCHECK);
    cmd.arg("baseline").arg(reference).arg("--output").arg(output);
    output_with_watchdog(&mut cmd)
}

fn portable(report: &Value) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("reference.json");
    let output = dir.path().join("baseline.json");
    std::fs::write(&input, serde_json::to_vec(report).unwrap()).unwrap();
    let out = run_baseline(&input, &output);
    assert!(out.status.success() && out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    (std::fs::read_to_string(output).unwrap(), String::from_utf8(out.stdout).unwrap())
}

#[test]
fn baseline_confirms_every_repeat_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let reference = dir.path().join("reference.json");
    let second = dir.path().join("second.json");
    let third = dir.path().join("PRIVATE.json");
    let output = dir.path().join("baseline.json");
    let original = run(&["--fault", "reply-twice"], &["--only", "J2,L4"]).report;
    let (bytes, summary) = portable(&original);
    std::fs::write(&reference, original.to_string()).unwrap();
    let mut repeat = original.clone();
    repeat["results"][0]["detail"] = "PRIVATE".into();
    repeat["results"].as_array_mut().unwrap().reverse();
    std::fs::write(&second, repeat.to_string()).unwrap();
    let confirm = |last: &std::path::Path| {
        let mut cmd = Command::new(LSPCHECK);
        cmd.arg("baseline")
            .arg(&reference)
            .arg("--confirm")
            .arg(&second)
            .arg("--confirm")
            .arg(last)
            .arg("--output")
            .arg(&output);
        output_with_watchdog(&mut cmd)
    };
    let alias = dir.path().join("alias.json");
    std::fs::hard_link(&second, &alias).unwrap();
    for repeated in [&reference, &second, &alias] {
        let out = confirm(repeated);
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("separate report"));
        assert!(!output.exists());
    }
    for (input, expected) in [
        ("PRIVATE".to_owned(), "invalid JSON"),
        (bytes.clone(), "expected schema"),
        (original.to_string().replace("duplicate-reply", "unsent-id"), "J2"),
    ] {
        std::fs::write(&third, input).unwrap();
        let out = confirm(&third);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(err.contains("--confirm 2") && err.contains(expected) && !err.contains("PRIVATE"), "{err}");
        assert!(out.stdout.is_empty() && !output.exists());
    }
    std::fs::write(&third, original.to_string()).unwrap();
    let out = confirm(&third);
    assert!(out.status.success() && out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(&output).unwrap(), bytes);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), summary);
    assert_eq!(confirm(&third).status.code(), Some(2));
    assert_eq!(std::fs::read_to_string(output).unwrap(), bytes);
}

#[test]
fn portable_baseline_records_failures_without_private_details() {
    let mut reference = run(&["--fault", "reply-twice"], &["--only", "J2,L3,L4"]).report;
    let (bytes, summary) = portable(&reference);
    assert_eq!(summary, "3 checks, accepted failures: J2\n");
    let baseline: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(baseline["schema"], "lspcheck-baseline-v1");
    assert_eq!(baseline["results"][0]["causes"], serde_json::json!(["duplicate-reply"]));
    reference["server"] = serde_json::json!(["PRIVATE"]);
    reference["profile"] = "PRIVATE".into();
    reference["results"][0]["detail"] = "PRIVATE".into();
    assert_eq!(portable(&reference), (bytes, summary));
    let (status, out, err) = compare_reports(&baseline, &reference, &["--strict"]);
    assert_eq!(status, 0, "{out}\n{err}");
    assert_eq!(out, "1 known failure, 2 unchanged\n");
    assert!(err.is_empty(), "{err}");

    let (status, out, err) = compare_reports(&reference, &baseline, &[]);
    assert_eq!(status, 2);
    assert!(out.is_empty() && !err.is_empty() && !err.contains("PRIVATE"), "{out}\n{err}");
}

#[test]
fn portable_baseline_catches_regressions_fixes_and_lost_coverage() {
    let only = ["--only", "J2,L3,L4"];
    let reference = run(&["--fault", "reinitialize"], &only);
    let baseline = serde_json::from_str(&portable(&reference.report).0).unwrap();
    let current = run(&["--fault", "reply-twice"], &only);
    let (status, out, err) = compare_reports(&baseline, &current.report, &["--strict"]);
    assert_eq!(status, 1, "{out}\n{err}");
    let regression = compare_row(&out, "REGRESSION");
    assert!(regression.contains("J2") && regression.contains("duplicate-reply"), "{out}");
    assert!(compare_row(&out, "FIXED").contains("L3"), "{out}");
    assert!(err.is_empty(), "{err}");

    let narrower = run(&[], &["--only", "L4"]);
    let (status, out, err) = compare_reports(&baseline, &narrower.report, &[]);
    assert_eq!(status, 2, "{out}\n{err}");
    assert!(out.contains("2 removed"), "{out}");
}

#[test]
fn portable_baseline_refuses_existing_output_paths() {
    let reference = run(&["--fault", "reinitialize"], &["--only", "J2,L3,L4"]);
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("reference.json");
    std::fs::write(&input, serde_json::to_vec(&reference.report).unwrap()).unwrap();
    let original = std::fs::read(&input).unwrap();
    let refused = |output: &std::path::Path, what: &str| {
        let out = run_baseline(&input, output);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{what}: {err}");
        assert!(out.stdout.is_empty() && err.contains("--output") && !err.contains(&*dir.path().to_string_lossy()));
        assert_eq!(std::fs::read(&input).unwrap(), original, "{what} changed the input");
    };

    refused(&input, "same input");

    let existing = dir.path().join("existing.json");
    std::fs::write(&existing, b"keep me").unwrap();
    refused(&existing, "existing output");
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");

    let hard = dir.path().join("hard.json");
    std::fs::hard_link(&input, &hard).unwrap();
    refused(&hard, "hard link");
    assert_eq!(std::fs::read(&hard).unwrap(), original);

    #[cfg(unix)]
    {
        let link = dir.path().join("symlink.json");
        std::os::unix::fs::symlink(&input, &link).unwrap();
        refused(&link, "symlink to input");
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());

        let dangling = dir.path().join("dangling.json");
        std::os::unix::fs::symlink(dir.path().join("missing.json"), &dangling).unwrap();
        refused(&dangling, "dangling symlink");
        assert!(std::fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
    }

    let missing = dir.path().join("missing/out.json");
    let out = run_baseline(&input, &missing);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!missing.exists());
}
