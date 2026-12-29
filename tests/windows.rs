// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! The job and the record of overlapping sessions are process-wide. Keep
//! this test in its own binary so it can't affect another test's children.

#![cfg(all(windows, feature = "standin"))]

use lspcheck::process::{ServerCommand, stop_children_with_lspcheck};
use lspcheck::session::{Options, Session};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::time::{Instant, sleep};

const STANDIN: &str = env!("CARGO_BIN_EXE_lspcheck-standin");

async fn start() -> Session {
    Session::start(&ServerCommand::new(&[STANDIN.into()]), Options::default()).await.unwrap()
}

async fn finish(mut server: Session) -> Option<String> {
    server.close_stdin();
    server.wait_exit(Instant::now() + Duration::from_secs(30)).await.expect("server didn't exit");
    let finish = server.finish(Duration::ZERO).await;
    assert!(!finish.killed);
    assert!(finish.leftovers.is_empty());
    finish.scan_error
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_never_claims_or_stops_another_sessions_processes() {
    stop_children_with_lspcheck();
    // Simulate a helper left in the job before a new session starts. The
    // server waits for input, so there is no race with a natural exit.
    let mut previous = Command::new(STANDIN).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let error = finish(start().await).await.expect("an earlier helper makes attribution uncertain");
    assert!(error.contains(&previous.id().to_string()), "{error}");
    assert!(previous.try_wait().unwrap().is_none());
    drop(previous.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(30);
    while previous.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "helper didn't exit");
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(finish(start().await).await, None);

    let first = start().await;
    let mut second = start().await;
    let error = finish(first).await.expect("the sessions overlapped");
    assert!(error.contains("overlapped"), "{error}");
    assert!(second.is_alive(), "ending the first session stopped the second");
    assert!(finish(second).await.is_some());
}
