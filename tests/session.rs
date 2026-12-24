// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Session-level guarantees, driven through the library.

#![cfg(all(unix, feature = "standin"))]

use lspcheck::checks::{self, Config, Verdict};
use lspcheck::message::{Id, Kind};
use lspcheck::process::ServerCommand;
use lspcheck::profile::Workspace;
use lspcheck::session::{CallError, Options, Session, WaitError, WriteError};
use serde_json::json;
use std::ffi::OsString;
use std::time::Duration;
use tokio::time::Instant;

const STANDIN: &str = env!("CARGO_BIN_EXE_lspcheck-standin");

#[tokio::test(flavor = "current_thread")]
async fn finishing_a_session_leaves_unrelated_children_alone() {
    let mut unrelated = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    let cmd = ServerCommand::new(&[OsString::from(STANDIN)]);
    let session = Session::start(&cmd, Options::default()).await.unwrap();
    let finish = session.finish(Duration::from_millis(200)).await;
    assert!(
        !finish.leftovers.iter().any(|p| p.pid == unrelated.id() as i32),
        "an unrelated child was reported as the server's: {:?}",
        finish.leftovers
    );
    assert!(unrelated.try_wait().unwrap().is_none(), "the unrelated child was stopped");
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
}

fn standin(args: &[&str]) -> ServerCommand {
    let mut argv = vec![OsString::from(STANDIN)];
    argv.extend(args.iter().map(OsString::from));
    ServerCommand::new(&argv)
}

#[tokio::test(flavor = "current_thread")]
async fn a_reused_id_waits_for_its_new_answer() {
    let mut s = Session::start(&standin(&["--fault", "ignore-dollar-request"]), Options::default()).await.unwrap();
    s.call("initialize", Some(json!({"processId": null, "rootUri": null, "capabilities": {}})), Duration::from_secs(5))
        .await
        .unwrap();
    let id = Id::int(7);
    s.request_with_id(&id, "workspace/symbol", Some(json!({"query": ""}))).await.unwrap();
    assert_eq!(
        s.request_with_id(&id, "workspace/symbol", None).await,
        Err(WriteError::DuplicateId("7".into())),
        "a second request can't reuse an outstanding id"
    );
    s.wait_response(&id, Instant::now() + Duration::from_secs(5)).await.unwrap();
    // Answered: the id may be reused, and the old answer doesn't count for the new request.
    s.request_with_id(&id, "$/never/answered", None).await.unwrap();
    let got = s.wait_response(&id, Instant::now() + Duration::from_millis(500)).await;
    assert_eq!(got.err(), Some(WaitError::Timeout));
    s.finish(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_call_to_a_server_that_doesnt_read_ends_by_its_deadline() {
    let cmd = ServerCommand::new(&[OsString::from("sleep"), OsString::from("30")]);
    let mut s = Session::start(&cmd, Options::default()).await.unwrap();
    let big = json!({"pad": "x".repeat(4 * 1024 * 1024)});
    let started = std::time::Instant::now();
    let got = s.call("lspcheck/big", Some(big), Duration::from_millis(500)).await;
    assert_eq!(got.err(), Some(CallError::Write(WriteError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
    s.finish(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn queued_output_cant_stretch_a_call_past_its_deadline() {
    // 150,000 log messages already queued when the call starts.
    let script = r#"import sys, time
body = b'{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":4,"message":"x"}}'
sys.stdout.buffer.write((b'Content-Length: %d\r\n\r\n' % len(body) + body) * 150000)
sys.stdout.buffer.flush()
time.sleep(30)
"#;
    let cmd = ServerCommand::new(&[
        OsString::from("python3"),
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(script),
    ]);
    let mut s = Session::start(&cmd, Options::default()).await.unwrap();
    // Let the reader queue the backlog.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let started = std::time::Instant::now();
    let got = s.call("lspcheck/test", None, Duration::from_millis(10)).await;
    assert!(got.is_err());
    // Taking in the backlog stops at the deadline instead of consuming all of it.
    assert!(s.messages.len() < 150_000, "consumed {} messages", s.messages.len());
    assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
    s.finish(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn taking_in_what_was_read_doesnt_wait_on_an_answer_it_cant_write() {
    // On shutdown this server sends its answer, a configuration request whose
    // answer is bigger than a pipe, and an error with id null, then stops
    // reading. Everything it sent must still be recorded, promptly.
    let mut s = Session::start(&standin(&["--fault", "shutdown-block"]), Options::default()).await.unwrap();
    let t = Duration::from_secs(5);
    s.call("initialize", Some(json!({"processId": null, "rootUri": null, "capabilities": {}})), t).await.unwrap();
    s.notify("initialized", Some(json!({}))).await.unwrap();
    s.call("shutdown", None, t).await.unwrap();
    // The rest is already written; take it in as the stdout task reads it.
    // Each call returns at once, whatever is still unanswered.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let null_reply = |s: &Session| s.messages.iter().any(|(_, m)| m.value.get("id") == Some(&serde_json::Value::Null));
    while !null_reply(&s) && std::time::Instant::now() < deadline {
        let started = std::time::Instant::now();
        s.take_in();
        assert!(started.elapsed() < Duration::from_secs(1), "take_in waited on an answer the server can't read");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(null_reply(&s), "the reply after the configuration request wasn't recorded");
    // The server may be waiting for that answer, so what it didn't send
    // can't be judged after it.
    assert!(s.incomplete_within(Duration::ZERO, s.elapsed()).is_some(), "an unanswered request went unnoticed");
    s.finish(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn finishing_records_what_was_read_but_never_taken_in() {
    // The server writes 1,000 log messages and one without "jsonrpc", then
    // exits. Nothing is received before `finish`, so every message is still
    // queued: the cross-scenario checks judge them only if `finish` records
    // them all.
    let script = r#"import sys
body = b'{"jsonrpc":"2.0","method":"window/logMessage","params":{"type":4,"message":"x"}}'
bad = b'{"method":"window/logMessage","params":{"type":4,"message":"no jsonrpc"}}'
frame = lambda b: b'Content-Length: %d\r\n\r\n' % len(b) + b
sys.stdout.buffer.write(frame(body) * 1000 + frame(bad))
sys.stdout.buffer.flush()
"#;
    let cmd = ServerCommand::new(&[
        OsString::from("python3"),
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(script),
    ]);
    let mut s = Session::start(&cmd, Options::default()).await.unwrap();
    assert!(s.wait_exit(Instant::now() + Duration::from_secs(30)).await.is_some(), "the server didn't exit");
    assert!(s.messages.is_empty(), "nothing should have been taken in yet");
    let finish = s.finish(Duration::from_millis(200)).await;
    assert_eq!(finish.messages.len(), 1001, "messages recorded at the end");
    let last = &finish.messages.last().unwrap().1.value;
    assert!(last.get("jsonrpc").is_none(), "the last message should be the one without jsonrpc: {last}");
    assert!(
        matches!(&finish.messages.last().unwrap().1.kind, Kind::Invalid(_)),
        "the queued malformed envelope must be classified for J5"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn requests_the_server_makes_at_startup_are_answered_before_shutdown() {
    // As texlab does, it asks one thing after another once initialized, and
    // exits if an answer reaches it after shutdown. The wait before shutdown
    // is far longer than the command line's, so a slow machine has time to
    // finish the chain.
    let cfg = Config {
        server: standin(&["--fault", "startup-request-chain"]),
        sentinel: None,
        request_timeout: Duration::from_secs(10),
        startup_timeout: Duration::from_secs(30),
        exit_timeout: Duration::from_secs(5),
        leftover_grace: Duration::from_millis(200),
        startup_settle: Duration::from_secs(3),
        large_document_mib: 1,
        max_body: 1024 * 1024,
        max_output: 1024 * 1024,
        transcripts: None,
        workspace: Workspace::default(),
        initialization_options: None,
        client_capabilities: None,
        configuration: None,
        allowed_descendants: Vec::new(),
        skip: Vec::new(),
        document: None,
        mutation: None,
    };
    let runs = checks::run(&cfg, &["L4".into(), "L5".into()]).await.unwrap();
    let results: Vec<_> = runs.iter().flat_map(|r| &r.results).collect();
    for id in ["L4", "L5"] {
        let verdicts: Vec<_> = results.iter().filter(|r| r.id == id).map(|r| r.verdict).collect();
        assert_eq!(verdicts, [Verdict::Pass], "{id}: {results:#?}");
    }
}
