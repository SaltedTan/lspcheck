// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! The check catalogue and the scenarios that exercise it.
//!
//! A scenario is one server process driven through one script. Most checks
//! belong to one scenario; the cross-cutting ones ([`CROSS_CUTTING`]) are
//! judged from what every scenario observed. A check that couldn't be reached
//! gets `error` or `not-exercised`, never `pass`. Incomplete evidence makes a
//! missing reply inconclusive when it could have held that reply; a rule
//! lspcheck directly saw broken remains a failure.

mod minimize;

use crate::capabilities::{self, Evidence, Judgement, Spot};
use crate::documents::{self, Change, OpenDoc, Published, Source, SyncKind, Version};
use crate::message::{self, Id, Kind, Message, Outcome, codes};
use crate::metamodel::{self, TooLarge};
use crate::mutation;
use crate::process::{Coverage, ProcInfo, ServerCommand, Unconfirmed};
use crate::profile::{self, Expect, Skip};
use crate::recovery;
use crate::session::{
    self, CallError, ExitWait, Finish, Options, Problem, Quiet, Recv, ServerRequest, Session, Unmatched, WaitError,
    WriteError,
};
use crate::text::{self, ContentChange, Encoding, Position};
use crate::transcript;
use crate::transport;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

/// Why a check exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Basis {
    /// A normative rule of the LSP or JSON-RPC specification.
    Must,
    /// A recommendation of the specification.
    Should,
    /// Hygiene the specification doesn't require.
    Policy,
}

impl Basis {
    pub fn label(self) -> &'static str {
        match self {
            Basis::Must => "MUST",
            Basis::Should => "SHOULD",
            Basis::Policy => "POLICY",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Area {
    Framing,
    JsonRpc,
    Lifecycle,
    Cancellation,
    Documents,
    CapabilitiesAndRobustness,
    Mutation,
}

impl Area {
    /// The area's name in reports.
    pub fn label(self) -> &'static str {
        match self {
            Area::Framing => "Framing",
            Area::JsonRpc => "JSON-RPC",
            Area::Lifecycle => "Lifecycle",
            Area::Cancellation => "Cancellation",
            Area::Documents => "Documents",
            Area::CapabilitiesAndRobustness => "Capabilities and robustness",
            Area::Mutation => "Mutation",
        }
    }
}

/// A check's identity and documentation.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CheckInfo {
    pub id: &'static str,
    pub area: Area,
    pub basis: Basis,
    pub title: &'static str,
    /// The rule's section of the specification.
    pub spec: &'static str,
}

const LSP: &str = "https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/";

macro_rules! check {
    ($id:literal, $area:ident, $basis:ident, $title:literal, $anchor:literal) => {
        CheckInfo { id: $id, area: Area::$area, basis: Basis::$basis, title: $title, spec: concat!("#", $anchor) }
    };
}

/// Every check lspcheck knows, in report order.
pub const CATALOGUE: &[CheckInfo] = &[
    check!("F1", Framing, Must, "Every byte on stdout belongs to a well-formed frame", "baseProtocol"),
    check!("F2", Framing, Must, "Content-Length counts the body's bytes, not its characters", "headerPart"),
    check!("F3", Framing, Must, "Input split across writes, down to single header bytes, is read", "baseProtocol"),
    check!("F4", Framing, Must, "Several frames in one write are all read", "baseProtocol"),
    check!("F5", Framing, Must, "Input with 2-, 3- and 4-byte UTF-8 characters keeps the stream in step", "headerPart"),
    check!("F6", Framing, Must, "A Content-Type header with charset=utf-8 from the client is accepted", "headerPart"),
    check!("F7", Framing, Should, "The legacy charset=utf8 spelling from the client is accepted", "contentPart"),
    check!("F8", Framing, Should, "A Content-Type the server sends declares UTF-8", "contentPart"),
    check!("J1", JsonRpc, Must, "A reply keeps its request's id: a number stays a number, exactly", "responseMessage"),
    check!("J2", JsonRpc, Must, "Exactly one response per request: none duplicated or unasked", "responseMessage"),
    check!("J3", JsonRpc, Must, "Notifications get no response, including unknown and $/ ones", "notificationMessage"),
    check!(
        "J4",
        JsonRpc,
        Must,
        "An unknown request gets MethodNotFound (-32601), including a $/ request",
        "dollarRequests"
    ),
    check!(
        "J5",
        JsonRpc,
        Must,
        "Envelopes are well formed: jsonrpc 2.0, one of result/error, an integer code",
        "responseMessage"
    ),
    check!("J6", JsonRpc, Must, "Concurrent requests are each answered with the right id", "requestMessage"),
    check!(
        "J7",
        JsonRpc,
        Must,
        "The server's own requests don't reuse an unanswered id, and it keeps serving after they are answered",
        "requestMessage"
    ),
    check!(
        "L1",
        Lifecycle,
        Should,
        "Before initialize, a request gets ServerNotInitialized (-32002) and a notification no reply",
        "initialize"
    ),
    check!("L2", Lifecycle, Must, "initialize returns capabilities and an offered position encoding", "initialize"),
    check!("L3", Lifecycle, Policy, "A second initialize gets an error and the server keeps serving", "initialize"),
    check!(
        "L4",
        Lifecycle,
        Must,
        "shutdown returns null (or an error) and the server keeps running until exit",
        "shutdown"
    ),
    check!("L5", Lifecycle, Should, "A request after shutdown gets InvalidRequest (-32600)", "shutdown"),
    check!("L6", Lifecycle, Should, "exit after shutdown ends the process with status 0", "exit"),
    check!("L7", Lifecycle, Should, "exit without shutdown ends the process with status 1", "exit"),
    check!("L8", Lifecycle, Policy, "End of input without exit ends the process", "exit"),
    check!("L9", Lifecycle, Policy, "No descendant process outlives the server", "exit"),
    check!("C1", Cancellation, Must, "A cancelled request still gets exactly one response", "cancelRequest"),
    check!("C2", Cancellation, Must, "Cancelling an unknown or finished request produces nothing", "cancelRequest"),
    check!("C3", Cancellation, Must, "No response to $/cancelRequest itself", "cancelRequest"),
    check!(
        "D1",
        Documents,
        Must,
        "Positions fall on character boundaries of the text, in the negotiated encoding",
        "position"
    ),
    check!(
        "D2",
        Documents,
        Must,
        "A diagnostics version is one the document had when the notification was read",
        "publishDiagnosticsParams"
    ),
    check!("D3", Documents, Must, "After a didChange, positions refer to the changed text", "textDocumentSync"),
    check!(
        "D4",
        Documents,
        Policy,
        "A request about a document that isn't open gets a response, and the server keeps serving",
        "textDocumentSync"
    ),
    check!("D5", Documents, Must, "Lines are split at \\n, \\r\\n and \\r", "textDocumentSync"),
    check!(
        "D6",
        Documents,
        Must,
        "A selectionRange result has one entry per position, each range contains its position, and each parent contains its child",
        "textDocument_selectionRange"
    ),
    check!(
        "K1",
        CapabilitiesAndRobustness,
        Must,
        "An advertised request, sent with valid parameters about an open document, isn't answered with MethodNotFound (-32601)",
        "serverCapabilities"
    ),
    check!(
        "K2",
        CapabilitiesAndRobustness,
        Must,
        "What the server sends validates against the LSP 3.17 meta-model: results, and its requests' and notifications' params",
        "metaModel"
    ),
    check!(
        "R1",
        CapabilitiesAndRobustness,
        Policy,
        "A well-framed body that isn't JSON gets ParseError (-32700) with id null or is ignored, and the server keeps serving",
        "responseMessage"
    ),
    check!(
        "R2",
        CapabilitiesAndRobustness,
        Policy,
        "A request with parameters of the wrong types gets an error response (InvalidParams preferred), and the server keeps serving",
        "responseMessage"
    ),
    check!(
        "R3",
        CapabilitiesAndRobustness,
        Policy,
        "A large document (default 4 MiB, configurable) is accepted or refused without the server failing",
        "textDocument_didOpen"
    ),
    check!(
        "R4",
        CapabilitiesAndRobustness,
        Policy,
        "Unusual but valid request ids round-trip exactly: 0, negative, the 32-bit extremes, an empty string, a long string, a non-ASCII string",
        "requestMessage"
    ),
    check!(
        "M1",
        Mutation,
        Policy,
        "The server doesn't exit, or close its output, while its source is mutated or being restored",
        "textDocument_didChange"
    ),
    check!(
        "M2",
        Mutation,
        Policy,
        "Every request about a mutated document gets a response (any result or error) within --timeout",
        "responseMessage"
    ),
    check!(
        "M3",
        Mutation,
        Policy,
        "Once the clean text is restored, the server's answers about it return to those it gave before the mutations",
        "textDocument_didChange"
    ),
];

/// Checks judged from every scenario's observations.
pub const CROSS_CUTTING: &[&str] = &["F1", "F2", "F8", "J1", "J2", "J3", "J5", "J7", "L9", "K2"];

/// Checks one scenario reports that every scenario's evidence can fail, so
/// every scenario runs when one is wanted: L2 judges each scenario's first
/// initialize (see [`settle_l2`]).
const SETTLED_ACROSS: &[&str] = &["L2"];

pub fn info(id: &str) -> &'static CheckInfo {
    CATALOGUE.iter().find(|c| c.id == id).unwrap_or_else(|| panic!("unknown check {id}"))
}

pub fn spec_url(c: &CheckInfo) -> String {
    format!("{LSP}{}", c.spec)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Pass,
    Fail,
    /// Not applicable to this server.
    Skip,
    /// Applicable, but the run produced no evidence either way.
    NotExercised,
    /// lspcheck or the environment failed, or evidence is incomplete; says nothing about the rule.
    Error,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Skip => "SKIP",
            Verdict::NotExercised => "N/E",
            Verdict::Error => "ERROR",
        }
    }
}

/// One check's outcome.
#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub id: &'static str,
    pub verdict: Verdict,
    pub detail: String,
    /// Only these errors can be grouped under a common startup diagnostic.
    /// Independent errors, such as K2's validator failing to start, stay visible.
    #[serde(skip)]
    pub(crate) blocked_by_startup: bool,
    /// Distinct violations observed across scenarios, independent of how
    /// many examples fit in the detail. Empty for checks without codes.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub causes: BTreeSet<String>,
    /// A missing answer is evidence only if its own wait was read in full,
    /// even when another violation already establishes the failure.
    #[serde(skip)]
    pub(crate) pending_causes: Vec<(&'static str, Duration, Duration)>,
    /// For K1: the methods its own scenario judged. The mutation scenario's
    /// sample isn't counted. The JSON report says when it is given.
    #[serde(skip)]
    pub methods: BTreeSet<&'static str>,
    /// An ordinary K1 answer cannot establish a fix for a mutation failure.
    #[serde(skip)]
    pub mutation_failure: bool,
    /// The scenario the evidence came from, or "all" for cross-cutting checks.
    pub scenario: &'static str,
    /// For a failure because expected replies never arrived: each request's
    /// send time and the end of its wait. The failure is inconclusive only
    /// if every window could hide a reply in evidence lspcheck missed.
    /// A failure seen directly has no windows.
    #[serde(skip)]
    pub absent_at: Vec<(Duration, Duration)>,
    /// For a failure because expected replies never arrived: what each window
    /// in `absent_at` was waiting for, and how the detail is worded, so
    /// settling can name only requests whose waits lspcheck read in full when
    /// another's may have hidden a reply. Parallel to `absent_at`.
    #[serde(skip)]
    pub absent_detail: Option<AbsentDetail>,
    /// For a verdict reached during the session on the assumption that
    /// lspcheck missed nothing in a window: what it would have been
    /// otherwise. Checked again when the session has ended and everything
    /// the server sent has been read, since a frame unfinished at the time
    /// may turn out to have been cut short.
    #[serde(skip)]
    pub unless_missed: Option<Recheck>,
}

/// How a failure about replies that never arrived is worded: a label for each
/// window in [`CheckResult::absent_at`], in the same order, and the text
/// around them. `CheckResult::settle` rebuilds the detail from it when only
/// some of the windows were incomplete, and leaves the detail as reported if
/// the labels and windows differ in number.
#[derive(Debug, Clone)]
pub struct AbsentDetail {
    pub each: Vec<String>,
    /// What follows the labels read in full.
    pub after: String,
    pub naming: AbsentNaming,
}

/// How an [`AbsentDetail`] names its labels.
#[derive(Debug, Clone)]
pub enum AbsentNaming {
    /// `<label><after> and N more; K others may have been answered unseen,
    /// because …`: the first label read in full, and the rest counted.
    First,
    /// `<before><label>, <label><after>; <unseen><label> may have been
    /// answered unseen, because …<tail>`: every label, in both lists.
    All { before: String, unseen: String, tail: String },
}

impl AbsentDetail {
    pub fn first(each: Vec<String>, after: String) -> Self {
        AbsentDetail { each, after, naming: AbsentNaming::First }
    }

    pub fn all(each: Vec<String>, before: String, after: String, unseen: String, tail: String) -> Self {
        AbsentDetail { each, after, naming: AbsentNaming::All { before, unseen, tail } }
    }
}

/// A verdict's alternative if lspcheck turns out to have missed something
/// in its evidence windows. `MISSED` in `detail` stands for the reason.
#[derive(Debug, Clone)]
pub enum Recheck {
    UnlessMissed {
        windows: Vec<(Duration, Duration)>,
        output_only: bool,
        verdict: Verdict,
        detail: String,
    },
    Failures(Vec<RecoveryFailure>),
    /// M3's pass: an error if a pushed baseline turns out not to be stable,
    /// else as `then`.
    Recovered {
        pushed: Vec<PushBaseline>,
        then: Box<Recheck>,
    },
    /// L6 or L7's failure for a server lspcheck saw still running a whole
    /// exit timeout after it went quiet: an error if, once the session has
    /// ended, the server may still have been waiting on lspcheck then (see
    /// `unquiet`).
    StillRunning(Quiet),
}

#[derive(Debug, Clone)]
pub struct RecoveryFailure {
    pub detail: String,
    pub windows: Vec<(Duration, Duration)>,
    /// The failing probe's baseline, if it is pushed diagnostics.
    pub pushed: Option<PushBaseline>,
}

impl CheckResult {
    /// Judges a verdict reached during the session again, now that
    /// everything read is known.
    fn settle(&mut self, finish: &Finish) {
        self.settle_absent(|from, to| finish.incomplete_within(from, to));
        // A verdict reached during the session that assumed nothing was
        // missed in its window.
        self.recheck(finish);
        if self.verdict == Verdict::Fail {
            for (code, from, to) in self.pending_causes.drain(..) {
                if finish.incomplete_within(from, to).is_none() {
                    self.causes.insert(code.into());
                }
            }
        } else {
            self.causes.clear();
        }
    }

    /// The half of [`settle`](Self::settle) for a failure because expected
    /// replies never arrived, given why a window may have been incomplete.
    /// Such a failure might be explained by evidence lspcheck didn't see while
    /// it waited: frames it skipped or couldn't read after it sent what should
    /// have been answered (a log line loses nothing, so it doesn't count), or,
    /// from any time before it stopped waiting, reading that stopped or its
    /// own side of the conversation failing. A failure seen directly, such as
    /// a wrong result, stands, and so does one whose wait had nothing go
    /// unseen. Only when every wait could hide a reply is it an error.
    fn settle_absent(&mut self, incomplete: impl Fn(Duration, Duration) -> Option<String>) {
        if self.verdict != Verdict::Fail || self.absent_at.is_empty() {
            return;
        }
        let missed: Vec<Option<String>> =
            self.absent_at.iter().map(|&(since, waited)| incomplete(since, waited)).collect();
        if missed.iter().all(Option::is_some) {
            let reasons: Vec<String> = missed.into_iter().flatten().collect();
            self.verdict = Verdict::Error;
            self.detail = format!("inconclusive, because {}: {}", reasons[0], self.detail);
            return;
        }
        self.name_absent_read(&missed);
    }

    /// Names, in a failure's detail, the requests whose waits lspcheck read in
    /// full (the first and how many more, or each), and the others, which may
    /// have been answered unseen (how many, or each), and why. Only for a
    /// detail reported with a label for each wait, and only when some wait,
    /// but not every one, was incomplete: when none was, the detail as
    /// reported is right. Labels that don't match the waits leave the detail
    /// as reported rather than name the wrong request.
    fn name_absent_read(&mut self, missed: &[Option<String>]) {
        let Some(wording) = self.absent_detail.as_ref().filter(|w| w.each.len() == missed.len()) else { return };
        let Some(why) = missed.iter().flatten().next() else { return };
        let (read, unseen): (Vec<_>, Vec<_>) =
            wording.each.iter().zip(missed).partition(|(_, missed)| missed.is_none());
        let read: Vec<&str> = read.into_iter().map(|(label, _)| label.as_str()).collect();
        let unseen: Vec<&str> = unseen.into_iter().map(|(label, _)| label.as_str()).collect();
        let Some(first) = read.first() else { return };
        let after = &wording.after;
        self.detail = match &wording.naming {
            AbsentNaming::First => {
                let more = if read.len() > 1 { format!(" and {} more", read.len() - 1) } else { String::new() };
                let others = if unseen.len() == 1 { "1 other".to_string() } else { format!("{} others", unseen.len()) };
                format!("{first}{after}{more}; {others} may have been answered unseen, because {why}")
            }
            AbsentNaming::All { before, unseen: noun, tail } => format!(
                "{before}{}{after}; {noun}{} may have been answered unseen, because {why}{tail}",
                read.join(", "),
                unseen.join(", ")
            ),
        };
    }

    fn recheck(&mut self, finish: &Finish) {
        let Some(again) = self.unless_missed.take() else { return };
        match again {
            Recheck::UnlessMissed { windows, output_only, verdict, detail } => {
                if let Some(why) = windows.iter().find_map(|&(from, to)| {
                    if output_only { finish.missed_output_within(from, to) } else { finish.incomplete_within(from, to) }
                }) {
                    self.verdict = verdict;
                    self.detail = detail.replace(MISSED, &why);
                }
            }
            Recheck::Failures(mut failures) => {
                let mut first = None;
                failures.retain(|failure| {
                    let why = match failure.windows.iter().find_map(|&(from, to)| finish.incomplete_within(from, to)) {
                        Some(why) => Some(format!(
                            "inconclusive, because {why}; a baseline or recovery window may be incomplete"
                        )),
                        None => failure
                            .pushed
                            .as_ref()
                            .and_then(|p| {
                                p.unstable(&finish.messages, |from, to| finish.missed_output_within(from, to))
                            })
                            .map(|why| format!("inconclusive, because {why}")),
                    };
                    match why {
                        Some(why) => {
                            first.get_or_insert(why);
                            false
                        }
                        None => true,
                    }
                });
                if let Some(failure) = failures.first() {
                    self.detail = format!(
                        "{}{}",
                        failure.detail,
                        if failures.len() > 1 { format!("; and {} more", failures.len() - 1) } else { String::new() }
                    );
                } else if let Some(why) = first {
                    self.verdict = Verdict::Error;
                    self.detail = format!("{why}: {}", self.detail);
                }
            }
            Recheck::StillRunning(quiet) => {
                let missed = finish.missed_output_within(Duration::ZERO, quiet.seen);
                if let Some(why) = unquiet(&quiet, finish.last_read, &finish.server_requests, &finish.messages, missed)
                {
                    self.verdict = Verdict::Error;
                    self.detail = format!(
                        "inconclusive: still running {} s after exit, but {why}, so it may be waiting on lspcheck",
                        seconds_3(quiet.seen.saturating_sub(quiet.sent))
                    );
                }
            }
            Recheck::Recovered { pushed, then } => match pushed
                .iter()
                .find_map(|p| p.unstable(&finish.messages, |from, to| finish.missed_output_within(from, to)))
            {
                Some(why) => {
                    self.verdict = Verdict::Error;
                    self.detail = format!("inconclusive, because {why}: {}", self.detail);
                }
                None => {
                    self.unless_missed = Some(*then);
                    self.recheck(finish);
                }
            },
        }
    }
}

/// Where a [`Recheck`]'s detail gives the reason something was missed.
const MISSED: &str = "\u{1}missed\u{1}";

/// How a run is set up.
#[derive(Debug, Clone)]
pub struct Config {
    pub server: ServerCommand,
    pub sentinel: Option<PathBuf>,
    pub request_timeout: Duration,
    pub startup_timeout: Duration,
    pub exit_timeout: Duration,
    /// How long descendants may take to exit after the server does.
    pub leftover_grace: Duration,
    /// How long L4 and L5 go on answering the server's requests before they
    /// send `shutdown`.
    pub startup_settle: Duration,
    /// Size of R3's document, in MiB.
    pub large_document_mib: usize,
    pub max_body: usize,
    pub max_output: usize,
    /// Write each scenario's transcript into this directory.
    pub transcripts: Option<PathBuf>,
    /// What a profile puts in each scenario's workspace.
    pub workspace: profile::Workspace,
    /// Sent as `initializationOptions` in every `initialize`.
    pub initialization_options: Option<Value>,
    /// The profile's client capabilities, merged over those of every
    /// `initialize` (see [`merge_patch`]).
    pub client_capabilities: Option<Value>,
    /// Dot-separated client capability paths the profile removes from every
    /// `initialize` before merging [`Config::client_capabilities`].
    pub remove_capabilities: Vec<String>,
    /// The settings `workspace/configuration` is answered from, also sent in
    /// a `workspace/didChangeConfiguration` after `initialized`.
    pub configuration: Option<Value>,
    /// Names of processes L9 allows to outlive the server.
    pub allowed_descendants: Vec<String>,
    /// Checks reported as skipped, and why.
    pub skip: Vec<Skip>,
    /// The profile's document for K1, instead of lspcheck's own.
    pub document: Option<profile::Document>,
    /// With `--mutate`, the mutation scenario's settings, its seed chosen.
    pub mutation: Option<profile::Mutation>,
    /// Try to shorten one reproduced failure after ordinary isolation.
    pub minimize: bool,
}

/// The files lspcheck writes into a scenario's workspace, and the one it
/// names there as never existing. A profile can't put files at these paths.
pub const OWN_FILES: &[&str] = &[DOC_A_FILE, DOC_B_FILE, UTF8_FILE, MISSING_FILE, LARGE_FILE, K1_FILE];
/// Document A, in the documents scenario.
const DOC_A_FILE: &str = "doc.txt";
/// Document B, in the documents scenario.
const DOC_B_FILE: &str = "crlf.txt";
/// The framing scenario's document with multibyte text (F5).
const UTF8_FILE: &str = "lspcheck-utf8.txt";
/// The large-document robustness scenario's file (R3).
const LARGE_FILE: &str = "lspcheck-large.txt";
/// The never-opened document D4 asks about, which must not exist.
const MISSING_FILE: &str = "missing.txt";
/// The capabilities scenario's document (K1), when the profile names none.
const K1_FILE: &str = "lspcheck-k1.txt";

/// What a scenario observed that cross-cutting checks use.
#[derive(Debug)]
pub struct Observations {
    pub problems: Vec<(Duration, Problem)>,
    /// A frame the stream was seen to end inside after lspcheck began
    /// stopping the server's processes (see [`crate::session::Finish::cut_short`]).
    pub cut_short: Option<(Duration, String)>,
    pub content_types: Vec<(Duration, String)>,
    pub non_ascii: Option<Duration>,
    pub miscounted: Vec<(Duration, String)>,
    pub unchecked: usize,
    pub killed: bool,
    pub leftovers: Vec<ProcInfo>,
    /// Processes found only through parent links lspcheck couldn't confirm.
    pub unconfirmed: Option<Unconfirmed>,
    pub coverage: Coverage,
    pub scan_error: Option<String>,
    pub not_stopped: Vec<ProcInfo>,
    pub limit: Option<(Duration, String)>,
    /// First complete JSON body lspcheck couldn't decode, if any.
    pub undecoded: Option<(Duration, String)>,
    /// Every message lspcheck decoded, in order.
    pub messages: Vec<(Duration, Message)>,
    /// When lspcheck sent `initialized`, if it did.
    pub initialized_at: Option<Duration>,
    /// Why evidence since `initialized` is incomplete, if it is.
    pub j3_incomplete: Option<String>,
    /// When a write of lspcheck's that stopped partway through a frame began.
    pub abandoned_at: Option<Duration>,
    /// How the json-rpc scenario's dedicated J3 exercise went, if it ran.
    pub j3_exercise: Option<(Verdict, String)>,
    /// L2's encoding rule on the session's first initialize, if its result
    /// had a capabilities object (see `settle_l2`).
    pub l2_encoding: Option<(Verdict, String)>,
    /// Why the session's first initialize may have had a result lspcheck
    /// didn't see, if it got none and lspcheck missed output while it waited.
    pub l2_unseen: Option<String>,
    /// Responses that matched no outstanding request, classified.
    pub unmatched: Vec<Unmatched>,
    /// Requests that were answered, with when their response was read.
    pub answered: Vec<(Duration, Id)>,
    /// The method of the request each matched response answered, by the
    /// response's index in `messages`.
    pub answered_methods: HashMap<usize, String>,
    /// Requests lspcheck sent whole, with when each was registered.
    pub sent: Vec<(Duration, Id)>,
    /// The server's requests, in the order they were read.
    pub server_requests: Vec<ServerRequest>,
}

/// Context for the terminal, retained even if `--only` filters out the
/// check that explains why a scenario couldn't run. Never a verdict.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartupError {
    Workspace(String),
    Launch(std::io::ErrorKind, String),
    Initialize(String),
}

/// One scenario's verdicts and observations.
#[derive(Debug)]
pub struct ScenarioRun {
    pub name: &'static str,
    pub results: Vec<CheckResult>,
    /// `None` when the server couldn't be started.
    pub observed: Option<Observations>,
    pub(crate) startup_error: Option<StartupError>,
    /// Where its transcript was written, if it was.
    pub transcript: Option<PathBuf>,
    /// What the mutation scenario ran, when this is it.
    pub mutation: Option<MutationSummary>,
}

/// What a mutation run did, for the report.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MutationSummary {
    pub seed: u64,
    /// The planner's [`mutation::FORMAT`]: a seed reproduces its plan under the same one.
    pub format: u32,
    /// The cases asked for.
    pub cases: u64,
    /// The cases that started.
    pub cases_run: u64,
    /// Why no further case started, when the run stopped before `cases`.
    pub stopped: Option<String>,
    /// The first failing or erroring cases, each run again alone
    /// ([step 6](../docs/source-mutations.md#step-6)). Never a verdict.
    pub isolated: Vec<Isolated>,
    /// Only when requested. Never contributes a verdict or a comparison input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimization: Option<minimize::Summary>,
    #[serde(skip)]
    pub(crate) trace: minimize::Trace,
    /// Informational server message counts and samples from the main run.
    pub messages: ServerMessages,
    /// The checks each case's own evidence failed or made an error.
    #[serde(skip)]
    pub troubles: Vec<Trouble>,
    /// M3's passes, by case and probe, and its errors for recoveries seen
    /// with evidence lspcheck may have missed: never a trouble, but they tell
    /// an isolated run's probe it judged from one it couldn't, and why.
    #[serde(skip)]
    pub recovered: Vec<Trouble>,
    /// Where each case that started began, by case number.
    #[serde(skip)]
    pub starts: Vec<CaseStart>,
    /// The run's deadline, once the baseline was taken.
    #[serde(skip)]
    pub run_deadline: Option<Instant>,
    /// When the first successfully delivered mutation write began.
    #[serde(skip)]
    pub first_change: Option<Duration>,
    /// When lspcheck began shutting the server down: the server's messages
    /// are counted from `first_change` until then.
    #[serde(skip)]
    pub shutdown_at: Option<Duration>,
    /// When each case began, so each message is put in the case under way
    /// when it was read.
    #[serde(skip)]
    pub case_times: Vec<(Duration, u64)>,
}

/// A check that a case's own evidence failed (`Fail`) or left unknown
/// (`Error`); for M3, also a probe that passed. Its result is settled when
/// the session ends by the rules that settle the reported verdicts, so a
/// failure that rested on evidence lspcheck turns out to have missed becomes
/// an error here as it does there.
#[derive(Debug, Clone)]
pub struct Trouble {
    pub case: u64,
    /// What it was seen in: a request's method, a recovery probe, or the
    /// step during which the server was lost.
    pub what: String,
    pub result: CheckResult,
    /// For an M2 failure: each request the case left unanswered, by method,
    /// and its wait. Settling names the methods in `what`.
    unanswered: Vec<(&'static str, Duration, Duration)>,
}

impl Trouble {
    fn new(case: u64, check: &str, verdict: Verdict, what: impl Into<String>) -> Self {
        Trouble { case, what: what.into(), result: result(MUTATION, check, verdict, ""), unanswered: Vec::new() }
    }

    /// Settles its result, as [`CheckResult::settle`] does, then names the
    /// methods an M2 trouble left unanswered. A failure leaves out a method
    /// whose every wait had output lspcheck didn't inspect, since its reply
    /// may have been there; an error, every wait such, names them all.
    fn settle(&mut self, finish: &Finish) {
        self.result.settle(finish);
        if self.unanswered.is_empty() {
            return;
        }
        let error = self.verdict() == Verdict::Error;
        let mut methods: Vec<&str> = Vec::new();
        for &(method, from, to) in &self.unanswered {
            if !methods.contains(&method) && (error || finish.incomplete_within(from, to).is_none()) {
                methods.push(method);
            }
        }
        self.what = name_methods(&methods);
    }

    fn check(&self) -> &'static str {
        self.result.id
    }

    fn verdict(&self) -> Verdict {
        self.result.verdict
    }

    /// Whether it failed or made an error, once settled.
    fn is_trouble(&self) -> bool {
        matches!(self.verdict(), Verdict::Fail | Verdict::Error)
    }
}

/// How many methods an M2 trouble names before "and N more".
const NAMED_METHODS: usize = 3;

/// `methods`, for a trouble's `what`: "a", "a and b", "a, b and c", or the
/// first [`NAMED_METHODS`] and how many more.
fn name_methods(methods: &[&str]) -> String {
    match methods {
        [] => String::new(),
        [only] => (*only).to_string(),
        _ if methods.len() > NAMED_METHODS => {
            format!("{} and {} more", methods[..NAMED_METHODS].join(", "), methods.len() - NAMED_METHODS)
        }
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// What carries over into case `case` from the cases before it: the request
/// round robin's cursor and each document's version.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseStart {
    pub case: u64,
    pub cursor: usize,
    pub versions: Vec<i64>,
}

/// A case of the main mutation run, run again alone in a fresh session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Isolated {
    pub case: u64,
    /// The transcript's file name, in `--transcripts`, when one was written.
    pub transcript: Option<String>,
    /// Whether every trouble the main run saw in the case was seen again:
    /// `false` when one the isolated run judged wasn't, otherwise `None`
    /// when one it couldn't judge wasn't, or when it didn't get as far as
    /// the case.
    pub reproduced: Option<bool>,
    pub detail: String,
}

/// How many failing or erroring cases are run again alone.
pub const ISOLATED_CASES: usize = 3;

/// Counts and samples of the server's Error and Warning messages.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServerMessages {
    pub errors: u64,
    pub warnings: u64,
    /// The first [`FIRST_MESSAGES`], in the order read.
    pub first: Vec<ServerMessage>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerMessage {
    /// The case under way when it was read, its restoration and recovery
    /// included.
    pub case: u64,
    /// `"error"` or `"warning"`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub method: String,
    /// Its text, cut to [`MESSAGE_CHARS`] characters: a crash dump can be
    /// megabytes, and the Markdown report goes into size-limited CI summaries.
    pub message: String,
}

/// How many of the server's messages the summary keeps.
pub const FIRST_MESSAGES: usize = 3;
/// The most characters of each kept message.
pub const MESSAGE_CHARS: usize = 200;

/// The server's Error and Warning messages among `messages` read in
/// `window`, each in the last of `cases` (start, case) begun by then. Only
/// the severity and the text are read: a message without an integer `type`
/// or a string `message` isn't counted (K2 judges its params).
fn server_messages(
    messages: &[(Duration, Message)],
    window: Range<Duration>,
    cases: &[(Duration, u64)],
) -> ServerMessages {
    let mut found = ServerMessages::default();
    for (at, m) in messages.iter().filter(|(at, _)| window.contains(at)) {
        let method = match &m.kind {
            Kind::Notification { method } if method == "window/showMessage" || method == "window/logMessage" => method,
            Kind::Request { method, .. } if method == "window/showMessageRequest" => method,
            _ => continue,
        };
        let field = |key: &str| m.value.get("params").and_then(|p| p.get(key));
        let (Some(kind), Some(text)) = (
            field("type").and_then(Value::as_number).and_then(message::integer_value),
            field("message").and_then(Value::as_str),
        ) else {
            continue;
        };
        let kind = match kind {
            1 => {
                found.errors += 1;
                "error"
            }
            2 => {
                found.warnings += 1;
                "warning"
            }
            _ => continue,
        };
        if found.first.len() < FIRST_MESSAGES {
            let case = cases.iter().rev().find(|(start, _)| start <= at).map_or(0, |&(_, case)| case);
            let message = match text.char_indices().nth(MESSAGE_CHARS) {
                Some((end, _)) => format!("{}…", &text[..end]),
                None => text.to_string(),
            };
            found.first.push(ServerMessage { case, kind, method: method.clone(), message });
        }
    }
    found
}

/// An isolated run of one case: the case, what carried over into it, and
/// the main run's deadline, which it keeps.
#[derive(Debug, Clone)]
struct Isolate {
    start: CaseStart,
    run_deadline: Instant,
    trial: Option<std::sync::Arc<minimize::Plan>>,
}

/// A scenario's name and the checks it alone reports.
pub struct Scenario {
    pub name: &'static str,
    pub checks: &'static [&'static str],
}

pub const SCENARIOS: &[Scenario] = &[
    Scenario { name: "lifecycle", checks: &["L2", "J4", "L4", "L6"] },
    Scenario { name: "json-rpc", checks: &["J6"] },
    Scenario { name: "not-json", checks: &["R1"] },
    Scenario { name: "odd-ids", checks: &["R4"] },
    Scenario { name: "pre-initialize", checks: &["L1"] },
    Scenario { name: "exit-without-shutdown", checks: &["L7"] },
    Scenario { name: "framing", checks: &["F4", "F3", "F5"] },
    Scenario { name: "content-type", checks: &["F6", "F7"] },
    Scenario { name: "after-initialize", checks: &["L3"] },
    Scenario { name: "after-shutdown", checks: &["L5"] },
    Scenario { name: "cancellation", checks: &["C1", "C2", "C3"] },
    Scenario { name: "documents", checks: &DOCUMENTS },
    Scenario { name: "wrong-params", checks: &["R2"] },
    Scenario { name: "large-document", checks: &["R3"] },
    Scenario { name: "capabilities", checks: &["K1"] },
    Scenario { name: "end-of-input", checks: &["L8"] },
    Scenario { name: MUTATION, checks: &["M1", "M2", "M3"] },
];

/// The opt-in scenario that mutates the profile's source
/// ([design](../docs/source-mutations.md)), run only with `--mutate`.
pub const MUTATION: &str = "mutation";
/// Why M1 to M3 are skipped without `--mutate`.
pub const MUTATION_OFF: &str = "mutation is off; pass --mutate";
/// Why M1 to M3 are skipped with nothing to mutate.
pub const NO_SEED_FILE: &str =
    "no seed file: the profile names none in [mutation].files and has no [document] to mutate";
/// The checks the mutation scenario extends: it judges them on its own
/// evidence as well, and `combine_extended` folds its verdict into the one
/// their own scenario gives.
pub const EXTENDED: &[&str] = &["D1", "D2", "D6", "K1"];

/// Runs the scenarios needed for `selected` (every check when empty) and
/// returns them with cross-cutting verdicts appended as a final "all" run.
pub async fn run(cfg: &Config, selected: &[String]) -> Result<Vec<ScenarioRun>, String> {
    run_with_progress(cfg, selected, |_, _, _| {}).await
}

/// Report each planned scenario immediately before attempting to start it.
/// A skipped scenario has no session. Isolation and minimisation belong to
/// the mutation scenario and share its original deadline.
pub async fn run_with_progress(
    cfg: &Config,
    selected: &[String],
    mut on_start: impl FnMut(usize, usize, &str),
) -> Result<Vec<ScenarioRun>, String> {
    let wants = |id: &str| selected.is_empty() || selected.iter().any(|s| s == id);
    let skipped = |id: &str| cfg.skip.iter().any(|s| s.id == id);
    // A scenario runs when one of its checks, or a cross-cutting check, is
    // wanted and not skipped. It then runs whole, as it would without the
    // skips, so skipping a check changes no other check's verdict.
    let judges = |id: &str| wants(id) && !skipped(id);
    let any_cross = CROSS_CUTTING.iter().chain(SETTLED_ACROSS).any(|c| judges(c));
    let any_extended = EXTENDED.iter().any(|c| judges(c));
    // Count and run the same plan. Only mutation can produce a synthetic
    // skip here, even when a cross-cutting check needs every other session.
    let mut plan = Vec::new();
    let mut skipped_mutation = None;
    for s in SCENARIOS {
        let wanted = s.checks.iter().any(|c| judges(c));
        if s.name == MUTATION {
            let skip = match &cfg.mutation {
                None => Some(MUTATION_OFF),
                Some(m) if m.seeds.is_empty() => Some(NO_SEED_FILE),
                Some(_) => None,
            };
            if let Some(why) = skip {
                if wanted {
                    skipped_mutation = Some(ScenarioRun {
                        name: s.name,
                        results: s.checks.iter().map(|id| result(s.name, id, Verdict::Skip, why)).collect(),
                        observed: None,
                        startup_error: None,
                        transcript: None,
                        mutation: None,
                    });
                }
                continue;
            }
        }
        if wanted || any_cross || (s.name == MUTATION && any_extended) {
            plan.push(s);
        }
    }
    let mut runs = Vec::new();
    for (index, s) in plan.iter().enumerate() {
        if s.name == MUTATION
            && let Some(warning) = cfg.mutation.as_ref().and_then(|m| m.start_window_warning(cfg.request_timeout))
        {
            // Advisory: a stderr that can't be written stops nothing.
            let _ = writeln!(std::io::stderr().lock(), "lspcheck: warning: {warning}");
        }
        on_start(index + 1, plan.len(), s.name);
        let mut run = run_scenario(s, cfg).await?;
        if s.name == MUTATION {
            isolate_cases(cfg, &mut run, &judges).await;
        }
        runs.push(run);
    }
    runs.extend(skipped_mutation);
    combine_extended(&mut runs);
    settle_l2(&mut runs);
    let cross: Vec<CheckResult> = [
        judge_f1(&runs),
        judge_f2(&runs),
        judge_f8(&runs),
        judge_j1(&runs),
        judge_j2(&runs),
        judge_j3(&runs),
        judge_j5(&runs),
        judge_j7(&runs),
        judge_l9(&runs, &cfg.allowed_descendants),
    ]
    .into_iter()
    .chain(judges("K2").then(|| judge_k2(&runs)))
    .collect();
    runs.push(ScenarioRun {
        name: "all",
        results: cross,
        observed: None,
        startup_error: None,
        transcript: None,
        mutation: None,
    });
    for run in &mut runs {
        run.results.retain(|r| wants(r.id));
    }
    for skip in cfg.skip.iter().filter(|s| wants(s.id)) {
        let detail = format!("skipped by the profile: {}", skip.reason);
        let owner = SCENARIOS.iter().find(|s| s.checks.contains(&skip.id)).map_or("all", |s| s.name);
        match runs.iter_mut().flat_map(|r| &mut r.results).find(|r| r.id == skip.id) {
            Some(r) => *r = result(r.scenario, skip.id, Verdict::Skip, detail),
            // Its scenario didn't run: nothing it judges was wanted.
            None => runs.push(ScenarioRun {
                name: owner,
                results: vec![result(owner, skip.id, Verdict::Skip, detail)],
                observed: None,
                startup_error: None,
                transcript: None,
                mutation: None,
            }),
        }
    }
    Ok(runs)
}

/// Runs the first [`ISOLATED_CASES`] cases of the mutation run whose own
/// evidence failed or made an error a check `judges` reports, those with a
/// failure first, each alone in a fresh session, and records in `run`'s
/// summary whether the troubles were seen again
/// ([step 6](../docs/source-mutations.md#step-6)). The isolated runs' own
/// verdicts and observations are dropped, so no verdict depends on them, and
/// a transcript that can't be written is noted in the case's detail.
async fn isolate_cases(cfg: &Config, run: &mut ScenarioRun, judges: &impl Fn(&str) -> bool) {
    let (Some(summary), Some(settings)) = (&mut run.mutation, &cfg.mutation) else { return };
    let Some(run_deadline) = summary.run_deadline else { return };
    let troubles: Vec<&Trouble> = summary.troubles.iter().filter(|t| t.is_trouble() && judges(t.check())).collect();
    let mut cases: Vec<u64> = troubles.iter().map(|t| t.case).collect();
    cases.sort_unstable();
    cases.dedup();
    // Cases with a failure first, then those with only errors, each in case order.
    cases.sort_by_key(|&case| !troubles.iter().any(|t| t.case == case && t.verdict() == Verdict::Fail));
    cases.truncate(ISOLATED_CASES);
    let scenario = SCENARIOS.iter().find(|s| s.name == MUTATION).expect("the mutation scenario is listed");
    // Startup, settle and baseline, and one case's budget.
    let needed = cfg.startup_timeout
        + 2 * settings.settle_timeout(cfg.startup_timeout)
        + settings.case_budget(cfg.request_timeout);
    let mut search = None;
    let mut sessions = 0;
    for case in cases {
        let Some(start) = summary.starts.iter().find(|s| s.case == case).cloned() else { continue };
        let left = run_deadline.saturating_duration_since(Instant::now());
        if left < needed {
            summary.isolated.push(Isolated {
                case,
                transcript: None,
                reproduced: None,
                detail: format!(
                    "not run: mutation.run_timeout left {} s, less than the {} s an isolated run may take",
                    left.as_secs(),
                    seconds(needed)
                ),
            });
            continue;
        }
        let file = format!("mutation-case-{case}.jsonl");
        let isolate = Isolate { start, run_deadline, trial: None };
        sessions += 1;
        let (mut alone, unwritten, _) = run_session(scenario, cfg, Some(isolate.clone()), Some(&file)).await;
        let (reproduced, mut detail) = match &alone.mutation {
            Some(m) if m.cases_run > 0 => compare_troubles(case, &summary.troubles, m, judges),
            Some(m) => {
                let why = m.stopped.as_deref().unwrap_or("no case started");
                (None, format!("not run: the isolated run stopped before the case: {why}"))
            }
            None => (None, format!("not run: {}", alone.results.first().map_or("", |r| r.detail.as_str()))),
        };
        if let Some(why) = unwritten {
            detail.push_str(&format!("; its transcript couldn't be written: {why}"));
        }
        if cfg.minimize
            && search.is_none()
            && reproduced == Some(true)
            && let Some(m) = &mut alone.mutation
        {
            search = minimize::Search::select(summary, m, isolate, judges);
        }
        let transcript = alone.transcript.is_some().then_some(file);
        summary.isolated.push(Isolated { case, transcript, reproduced, detail });
    }
    // Finish ordinary isolation first so extra attempts never displace it.
    if cfg.minimize {
        summary.minimization = Some(match search {
            Some(search) => search.run(scenario, cfg, settings, needed, sessions).await,
            None => minimize::Summary::skipped(sessions),
        });
        summary.trace = minimize::Trace::default();
    }
}

/// `case`'s troubles in checks `judges` reports: the first of each check and
/// verdict, in catalogue order.
fn troubles_of<'a>(troubles: &'a [Trouble], case: u64, judges: &impl Fn(&str) -> bool) -> Vec<&'a Trouble> {
    let mut of: Vec<&Trouble> = Vec::new();
    for t in troubles.iter().filter(|t| t.case == case && t.is_trouble() && judges(t.check())) {
        if !of.iter().any(|o| (o.check(), o.verdict()) == (t.check(), t.verdict())) {
            of.push(t);
        }
    }
    of.sort_by_key(|t| (CATALOGUE.iter().position(|c| c.id == t.check()), rank(t.verdict())));
    of
}

/// Whether the isolated run `alone` saw again every trouble the main run saw
/// in case `case` (among `troubles`, the main run's), and a line saying which
/// it saw, naming what each was seen in. A trouble not seen again that the
/// isolated run couldn't judge leaves the answer unknown, unless another,
/// judged, wasn't seen either.
fn compare_troubles(
    case: u64,
    troubles: &[Trouble],
    alone: &MutationSummary,
    judges: &impl Fn(&str) -> bool,
) -> (Option<bool>, String) {
    let main = troubles_of(troubles, case, judges);
    let again = troubles_of(&alone.troubles, case, judges);
    let label = |t: &Trouble| format!("{} {} in {}", t.check(), t.verdict().label(), t.what);
    let (mut seen, mut unseen, mut unknown) = (Vec::new(), Vec::new(), Vec::new());
    for &t in &main {
        let same = |a: &&Trouble| a.case == case && (a.check(), a.verdict()) == (t.check(), t.verdict());
        let both = troubles.iter().filter(same).find(|m| alone.troubles.iter().filter(same).any(|a| a.what == m.what));
        match (both, alone.troubles.iter().find(same)) {
            (Some(m), _) => seen.push(label(m)),
            (None, Some(a)) => seen.push(format!("{}, alone in {}", label(t), a.what)),
            (None, None) => match unjudged(t, troubles, alone) {
                Some(why) => unknown.push(format!("{} not judged alone: {why}", label(t))),
                None => unseen.push(format!("{} not seen again", label(t))),
            },
        }
    }
    let extra = again.iter().filter(|a| !main.iter().any(|t| (t.check(), t.verdict()) == (a.check(), a.verdict())));
    let reproduced = if !unseen.is_empty() {
        Some(false)
    } else if !unknown.is_empty() {
        None
    } else {
        Some(true)
    };
    let head = match reproduced {
        Some(true) => "reproduced",
        Some(false) => "not reproduced",
        None => "unknown",
    };
    if reproduced != Some(true) {
        for s in &mut seen {
            s.push_str(" seen again");
        }
    }
    let parts: Vec<String> = unseen
        .into_iter()
        .chain(seen)
        .chain(unknown)
        .chain(extra.map(|a| format!("alone, also {}", label(a))))
        .collect();
    (reproduced, format!("{head}: {}", parts.join("; ")))
}

/// Why the isolated run `alone` couldn't judge trouble `t` of the main run's
/// troubles, `main`, if it couldn't. M3 is judged per probe: an isolated run
/// judged it if one of the probes the main run's troubles of the same case
/// and verdict named passed or failed there, after the end-of-session
/// rechecks. Any other check is judged unless the isolated run stopped.
fn unjudged(t: &Trouble, main: &[Trouble], alone: &MutationSummary) -> Option<String> {
    let stopped = alone.stopped.as_ref().map(|why| format!("the isolated run stopped: {why}"));
    if t.check() != "M3" {
        return stopped;
    }
    let probes: Vec<&str> = main
        .iter()
        .filter(|m| m.case == t.case && (m.check(), m.verdict()) == (t.check(), t.verdict()))
        .map(|m| m.what.as_str())
        .collect();
    let mut outcomes = alone
        .troubles
        .iter()
        .chain(&alone.recovered)
        .filter(|a| a.case == t.case && a.check() == "M3")
        .filter(|a| probes.contains(&a.what.as_str()));
    if outcomes.clone().any(|a| matches!(a.verdict(), Verdict::Pass | Verdict::Fail)) {
        return None;
    }
    Some(match outcomes.next() {
        Some(a) => format!("{} was inconclusive", a.what),
        None => stopped.unwrap_or_else(|| format!("no stable baseline for {}", t.what)),
    })
}

/// How a verdict ranks when two scenarios judge the same check: a failure
/// anywhere fails, then an error, a pass, no evidence, and a skip.
fn rank(v: Verdict) -> u8 {
    match v {
        Verdict::Fail => 4,
        Verdict::Error => 3,
        Verdict::Pass => 2,
        Verdict::NotExercised => 1,
        Verdict::Skip => 0,
    }
}

/// Fails L2, which the lifecycle scenario reports, when another scenario's
/// first initialize got a `positionEncoding` its own offer ruled out, naming
/// each such scenario and its offer. Every scenario's offer is the profile's
/// over its own capabilities, and a server may choose differently for each.
/// The result then comes from the first scenario with a violation, so the
/// report links its transcript. Without a violation, a pass is inconclusive
/// when a scenario's first initialize got no result lspcheck saw and it
/// missed output meanwhile.
fn settle_l2(runs: &mut [ScenarioRun]) {
    // Each failing detail once, with the scenarios that got it.
    let mut failures: Vec<(&str, Vec<&'static str>)> = Vec::new();
    for r in runs.iter() {
        let Some((Verdict::Fail, detail)) = r.observed.as_ref().and_then(|o| o.l2_encoding.as_ref()) else { continue };
        match failures.iter_mut().find(|(d, _)| d == detail) {
            Some((_, names)) => names.push(r.name),
            None => failures.push((detail, vec![r.name])),
        }
    }
    if failures.is_empty() {
        return unseen_l2(runs);
    }
    // A failure only the lifecycle scenario saw is L2's own detail.
    let lifecycle_only = failures.iter().all(|(_, names)| names == &["lifecycle"]).then(|| failures[0].0.to_string());
    let lifecycle_encoding = failures.iter().any(|(_, names)| names.contains(&"lifecycle"));
    let first_failing = failures[0].1[0];
    let parts: Vec<String> = failures
        .iter()
        .map(|(detail, names)| {
            let s = if names.len() == 1 { "" } else { "s" };
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let [init @ .., last] = names.as_slice() else { unreachable!("a failure has a scenario") };
            let names = if init.is_empty() { last.clone() } else { format!("{} and {last}", init.join(", ")) };
            format!("in the {names} scenario{s}, {detail}")
        })
        .collect();
    let Some(l2) = runs.iter_mut().flat_map(|r| &mut r.results).find(|r| r.id == "L2") else { return };
    let (scenario, detail) = match lifecycle_only {
        Some(_) if l2.verdict == Verdict::Fail => return,
        // The violation was seen, so it outweighs an end lspcheck couldn't
        // judge, such as an `initialized` it couldn't send.
        Some(detail) => (l2.scenario, detail),
        None => {
            // A failure of the lifecycle scenario's other than the encoding's.
            let own = (l2.verdict == Verdict::Fail && !lifecycle_encoding)
                .then(|| format!("in the lifecycle scenario, {}", l2.detail));
            let scenario = if own.is_some() { l2.scenario } else { first_failing };
            (scenario, own.into_iter().chain(parts).collect::<Vec<_>>().join("; "))
        }
    };
    *l2 = result(scenario, "L2", Verdict::Fail, detail);
}

/// Makes a passing L2 an error when a scenario's first initialize got no
/// result lspcheck saw and lspcheck missed output while it waited: the
/// result may have been there, with an encoding the offer ruled out. The
/// result comes from the first such scenario.
fn unseen_l2(runs: &mut [ScenarioRun]) {
    let unseen: Vec<(&'static str, String)> =
        runs.iter().filter_map(|r| Some((r.name, r.observed.as_ref()?.l2_unseen.clone()?))).collect();
    let Some(&(first, _)) = unseen.first() else { return };
    let Some(l2) = runs.iter_mut().flat_map(|r| &mut r.results).find(|r| r.id == "L2") else { return };
    if l2.verdict != Verdict::Pass {
        return;
    }
    let each: Vec<String> = unseen.iter().map(|(name, why)| format!("in the {name} scenario, {why}")).collect();
    let mut detail = format!(
        "inconclusive, because a first initialize got no result lspcheck saw, and it may have been in output \
         lspcheck didn't see: {}",
        each.join("; ")
    );
    if !l2.detail.is_empty() {
        detail = format!("{detail} ({})", l2.detail);
    }
    *l2 = result(first, "L2", Verdict::Error, detail);
}

/// Folds the mutation scenario's verdict for each check it extends into the
/// one the check's own scenario gives: the higher-ranked verdict wins (the
/// own scenario's on a tie), with the scenario it came from, and the detail
/// gives both, each with its scenario. Causes from both runs are kept, and
/// K1's method coverage from the capabilities scenario, whichever wins.
/// A check whose own scenario didn't judge it keeps the mutation verdict.
fn combine_extended(runs: &mut [ScenarioRun]) {
    let Some(m) = runs.iter().position(|r| r.name == MUTATION) else { return };
    for id in EXTENDED {
        let Some(i) = runs[m].results.iter().position(|r| r.id == *id) else { continue };
        let Some((o, j)) = runs
            .iter()
            .enumerate()
            .filter(|(o, _)| *o != m)
            .find_map(|(o, r)| r.results.iter().position(|r| r.id == *id).map(|j| (o, j)))
        else {
            continue;
        };
        let theirs = runs[m].results.remove(i);
        let own = &runs[o].results[j];
        let (winner, other) = if rank(theirs.verdict) > rank(own.verdict) { (&theirs, own) } else { (own, &theirs) };
        let part = |r: &CheckResult| {
            let detail = if r.detail.is_empty() { String::new() } else { format!(": {}", r.detail) };
            format!("{} in the {} scenario{detail}", r.verdict.label(), r.scenario)
        };
        let mut combined = result(winner.scenario, id, winner.verdict, format!("{}; {}", part(winner), part(other)));
        combined.causes = own.causes.union(&theirs.causes).cloned().collect();
        combined.methods = own.methods.clone();
        combined.mutation_failure = theirs.mutation_failure;
        runs[o].results[j] = combined;
    }
}

/// Runs one scenario. Errors only when its transcript can't be written.
async fn run_scenario(scenario: &'static Scenario, cfg: &Config) -> Result<ScenarioRun, String> {
    match run_session(scenario, cfg, None, Some(&format!("{}.jsonl", scenario.name))).await {
        (run, None, _) => Ok(run),
        (_, Some(why), _) => Err(why),
    }
}

/// Runs one scenario, or with `isolate` one case of the mutation scenario
/// alone, writing its transcript as `file` in `--transcripts`; with the run,
/// why its transcript couldn't be written, if it couldn't. A minimisation
/// trial passes no file and gets the events back for deferred publication.
async fn run_session(
    scenario: &'static Scenario,
    cfg: &Config,
    isolate: Option<Isolate>,
    file: Option<&str>,
) -> (ScenarioRun, Option<String>, Vec<session::Event>) {
    let name = scenario.name;
    let unstarted = |detail: String, startup_error| ScenarioRun {
        name,
        results: scenario.checks.iter().map(|id| startup_blocked(name, id, detail.clone())).collect(),
        observed: None,
        startup_error: Some(startup_error),
        transcript: None,
        mutation: None,
    };
    let workspace = match tempfile::Builder::new().prefix("lspcheck-").tempdir() {
        Ok(dir) => dir,
        Err(e) => {
            let detail = format!("could not create a workspace: {e}");
            // tempfile's detail includes a different random name per attempt.
            // Keep it in reports, but identify the common parent in the terminal.
            let message = format!("could not create a workspace in {:?}: {}", std::env::temp_dir(), e.kind());
            return (unstarted(detail, StartupError::Workspace(message)), None, Vec::new());
        }
    };
    let root = workspace.path().to_path_buf();
    // The URIs lspcheck builds should match the ones a server derives from
    // the real path (on macOS, /var is /private/var; on Windows, TEMP may
    // hold a short name such as RUNNER~1).
    let root = real_path(&root).unwrap_or(root);
    if let Err(e) = profile::populate(&root, &cfg.workspace) {
        let detail = format!("could not copy the profile's files into the workspace: {e}");
        return (unstarted(detail.clone(), StartupError::Workspace(detail)), None, Vec::new());
    }
    let opts = Options {
        sentinel: cfg.sentinel.clone(),
        temporary: Some(root.clone()),
        max_body: cfg.max_body,
        max_output: cfg.max_output,
        workspace_folders: json!([{"uri": file_uri(&root), "name": "workspace"}]),
        configuration: cfg.configuration.clone(),
        ..Options::default()
    };
    let mut cmd = cfg.server.clone();
    if cmd.cwd.is_none() {
        cmd.cwd = Some(root.clone());
    }
    let session = match Session::start(&cmd, opts).await {
        Ok(s) => s,
        Err(e) => {
            let detail = format!("could not start {}: {e}", cfg.server.display());
            return (unstarted(detail, StartupError::Launch(e.kind(), e.to_string())), None, Vec::new());
        }
    };
    let mut ctx = Ctx {
        s: session,
        cfg,
        root,
        results: Vec::new(),
        scenario: name,
        j3_exercise: None,
        l2_encoding: None,
        initialize_tried: false,
        l2_unseen: None,
        withdrawable: Withdrawable::default(),
        k1_pending: None,
        mutation: None,
        isolate,
        offered: Vec::new(),
    };
    // The workspace, so a transcript of this scenario can be replayed in a
    // recreated one (files written later are recorded when they are written),
    // and the settings, so a replay answers the server's questions alike.
    ctx.record_workspace();
    if let Some(settings) = &cfg.configuration {
        ctx.s.record_configuration(settings.clone());
    }
    match name {
        "lifecycle" => lifecycle(&mut ctx).await,
        "json-rpc" => json_rpc(&mut ctx).await,
        // These end with a graceful shutdown, not cleanup's kill, so output
        // still in flight is read whole and leftovers are seen by L9.
        "not-json" => not_json(&mut ctx).await,
        "odd-ids" => {
            if odd_ids(&mut ctx).await {
                leave(&mut ctx).await;
            }
        }
        "pre-initialize" => pre_initialize(&mut ctx).await,
        "exit-without-shutdown" => exit_without_shutdown(&mut ctx).await,
        "framing" => framing(&mut ctx).await,
        "content-type" => content_type(&mut ctx).await,
        "after-initialize" => {
            if after_initialize(&mut ctx).await {
                leave(&mut ctx).await;
            }
        }
        "after-shutdown" => after_shutdown(&mut ctx).await,
        "cancellation" => cancellation(&mut ctx).await,
        "documents" => documents(&mut ctx).await,
        "wrong-params" => {
            if wrong_params(&mut ctx).await {
                leave(&mut ctx).await;
            }
        }
        "large-document" => {
            if large_document_scenario(&mut ctx).await {
                leave(&mut ctx).await;
            }
        }
        "capabilities" => capabilities_scenario(&mut ctx).await,
        "end-of-input" => end_of_input(&mut ctx).await,
        MUTATION => mutation_scenario(&mut ctx).await,
        _ => unreachable!("unknown scenario {name}"),
    }
    let Ctx { s, mut results, j3_exercise, l2_encoding, l2_unseen, k1_pending, mut mutation, isolate, .. } = ctx;
    // A scenario that stopped without beginning a shutdown counts the
    // server's messages up to its cleanup, not during it.
    let stopping = s.elapsed();
    let mut finish = s.finish(cfg.leftover_grace).await;
    // The sentinel no longer minds it, so it goes before the judging.
    drop(workspace);
    if isolate.is_none()
        && let Some(m) = &mut mutation
        && let Some(from) = m.first_change
    {
        m.messages = server_messages(&finish.messages, from..m.shutdown_at.unwrap_or(stopping), &m.case_times);
    }
    if let (Some(K1Pending::Mutation { asked, withdrawable }), Some(m)) = (&k1_pending, &mut mutation) {
        for a in k1_not_found(asked, withdrawable, &finish).0 {
            if let Some(case) = a.case {
                m.troubles.push(Trouble::new(case, "K1", Verdict::Fail, a.method));
                if cfg.minimize {
                    m.trace.not_found(case, a);
                }
            }
        }
    }
    if let Some(pending) = k1_pending
        && let Some((judgement, evidence)) = judge_k1(pending, &finish)
    {
        let (verdict, detail) = match judgement {
            Judgement::Fail(detail) => (Verdict::Fail, detail),
            Judgement::Error(detail) => (Verdict::Error, detail),
            Judgement::NotExercised(detail) => (Verdict::NotExercised, detail),
            Judgement::Pass(detail) => (Verdict::Pass, detail),
        };
        let mut r = result(name, "K1", verdict, detail);
        r.causes = evidence.not_found.into_iter().map(str::to_owned).collect();
        r.methods = evidence.judged;
        r.mutation_failure = name == MUTATION && verdict == Verdict::Fail;
        results.push(r);
    }
    // If lifecycle stopped at initialize, J4, L4 and L6 get the generic
    // fallback below. Keep the actual reason from L2 after settling it,
    // before the cross-scenario judgement or check selection can replace it.
    let stopped_at_init = matches!(results.as_slice(), [r] if r.id == "L2");
    for id in scenario.checks {
        if !results.iter().any(|r| r.id == *id) {
            results.push(result(name, id, Verdict::Error, "the scenario ended before reaching this check"));
        }
    }
    // The verdicts, and each mutation case's own, judged again now that
    // everything read is known.
    for r in &mut results {
        r.settle(&finish);
    }
    let startup_error = stopped_at_init.then(|| StartupError::Initialize(results[0].detail.clone()));
    for t in mutation.iter_mut().flat_map(|m| m.troubles.iter_mut().chain(&mut m.recovered)) {
        t.settle(&finish);
    }
    if cfg.minimize
        && let Some(m) = &mut mutation
    {
        m.trace.finish(&finish);
    }
    let mut events = Vec::new();
    let (transcript, unwritten) = match cfg.transcripts.as_ref().zip(file) {
        Some((dir, file)) => {
            let path = dir.join(file);
            match transcript::write(&path, &finish.transcript) {
                Ok(()) => (Some(path), None),
                Err(e) => (None, Some(format!("can't write {}: {e}", path.display()))),
            }
        }
        None => {
            if file.is_none() && cfg.transcripts.is_some() {
                events = std::mem::take(&mut finish.transcript);
            }
            (None, None)
        }
    };
    (
        ScenarioRun {
            name,
            results,
            observed: Some(observations(finish, j3_exercise, l2_encoding, l2_unseen)),
            startup_error,
            transcript,
            mutation,
        },
        unwritten,
        events,
    )
}

fn observations(
    f: Finish,
    j3_exercise: Option<(Verdict, String)>,
    l2_encoding: Option<(Verdict, String)>,
    l2_unseen: Option<L2Unseen>,
) -> Observations {
    let (l2_encoding, l2_unseen) = match l2_unseen {
        Some(u) => late_l2(&f, u, l2_encoding),
        None => (l2_encoding, None),
    };
    Observations {
        problems: f.problems,
        cut_short: f.cut_short,
        content_types: f.content_types,
        non_ascii: f.non_ascii,
        miscounted: f.miscounted,
        unchecked: f.unchecked,
        killed: f.killed,
        leftovers: f.leftovers,
        unconfirmed: f.unconfirmed,
        coverage: f.coverage,
        scan_error: f.scan_error,
        not_stopped: f.not_stopped,
        limit: f.limit,
        undecoded: f.undecoded,
        messages: f.messages,
        initialized_at: f.initialized_at,
        j3_incomplete: f.j3_incomplete,
        abandoned_at: f.abandoned_at,
        j3_exercise,
        l2_encoding,
        l2_unseen,
        unmatched: f.unmatched,
        answered: f.answered,
        answered_methods: f.answered_methods,
        sent: f.sent,
        server_requests: f.server_requests,
    }
}

fn startup_blocked(scenario: &'static str, id: &str, detail: impl Into<String>) -> CheckResult {
    CheckResult { blocked_by_startup: true, ..result(scenario, id, Verdict::Error, detail) }
}

fn result(scenario: &'static str, id: &str, verdict: Verdict, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id: info(id).id,
        verdict,
        detail: detail.into(),
        blocked_by_startup: false,
        causes: BTreeSet::new(),
        pending_causes: Vec::new(),
        methods: BTreeSet::new(),
        mutation_failure: false,
        scenario,
        absent_at: Vec::new(),
        absent_detail: None,
        unless_missed: None,
    }
}

struct Ctx<'a> {
    s: Session,
    cfg: &'a Config,
    root: PathBuf,
    results: Vec<CheckResult>,
    scenario: &'static str,
    /// How the json-rpc scenario's dedicated J3 exercise went.
    j3_exercise: Option<(Verdict, String)>,
    /// L2's encoding rule on the first initialize, if it got a result.
    l2_encoding: Option<(Verdict, String)>,
    /// Whether [`Ctx::initialize_reply`] has sent an initialize.
    initialize_tried: bool,
    /// The first initialize, if its wait ended without a reply: a result
    /// read later is judged, and output missed meanwhile may have held it.
    l2_unseen: Option<L2Unseen>,
    /// What may excuse a K1 MethodNotFound, from the last initialize that
    /// got a result.
    withdrawable: Withdrawable,
    k1_pending: Option<K1Pending>,
    /// What the mutation scenario ran.
    mutation: Option<MutationSummary>,
    /// Set when the mutation scenario runs one case alone.
    isolate: Option<Isolate>,
    /// The `positionEncodings` of the last initialize
    /// [`Ctx::initialize_prepared`] sent and got a result for, which L2 and
    /// the negotiated encoding judge its reply against. L3's second
    /// initialize, whose reply is judged only for being an error, doesn't
    /// change it.
    offered: Vec<String>,
}

/// Why initialization didn't succeed.
enum InitFailure {
    /// A protocol violation: the server broke a rule.
    Violation(String),
    /// No reply arrived, which unseen evidence might explain.
    Absent(String),
    /// A lawful outcome that still stops the scenario (an initialize error, a slow start).
    Blocked(String),
}

impl Ctx<'_> {
    /// Records the workspace and the files in it, for a replay.
    fn record_workspace(&self) {
        self.s.record_workspace(
            self.root.clone(),
            workspace_files(&self.root, &self.cfg.workspace.names),
            self.cfg.workspace.directories.clone(),
        );
    }

    /// `initialize` params with the profile's `initializationOptions` and its
    /// changes to the client capabilities, if any, and without
    /// `workspaceFolders` unless the resulting capabilities say the client
    /// has them.
    fn with_profile(&self, mut params: Value) -> Value {
        if let Some(options) = &self.cfg.initialization_options {
            params["initializationOptions"] = options.clone();
        }
        profile_capabilities(
            &mut params["capabilities"],
            &self.cfg.remove_capabilities,
            self.cfg.client_capabilities.as_ref(),
        );
        // A client without workspace folders sends none; `rootUri` still
        // names the workspace.
        if !matches!(params.pointer("/capabilities/workspace/workspaceFolders"), Some(&Value::Bool(true)))
            && let Some(params) = params.as_object_mut()
        {
            params.remove("workspaceFolders");
        }
        params
    }

    fn report(&mut self, id: &str, verdict: Verdict, detail: impl Into<String>) {
        let r = result(self.scenario, id, verdict, detail);
        self.results.push(r);
    }

    fn pass(&mut self, id: &str) {
        self.report(id, Verdict::Pass, "");
    }

    /// Reports a verdict that depends on lspcheck having missed nothing
    /// between `from` and `to`. `judge` gives the verdict and detail, given
    /// why something may have been missed if it may have. What lspcheck finds
    /// only later that it missed in that window is judged again when the
    /// session ends.
    fn report_judged(
        &mut self,
        id: &str,
        from: Duration,
        to: Duration,
        judge: impl Fn(Option<&str>) -> (Verdict, String),
    ) {
        self.report_judged_on(id, from, to, false, judge);
    }

    /// [`Ctx::report_judged`] for a verdict about what the server wrote, not
    /// what it answered: only output lspcheck missed counts, not a request
    /// of the server's it couldn't answer.
    fn report_judged_output(
        &mut self,
        id: &str,
        from: Duration,
        to: Duration,
        judge: impl Fn(Option<&str>) -> (Verdict, String),
    ) {
        self.report_judged_on(id, from, to, true, judge);
    }

    fn report_judged_on(
        &mut self,
        id: &str,
        from: Duration,
        to: Duration,
        output_only: bool,
        judge: impl Fn(Option<&str>) -> (Verdict, String),
    ) {
        let missed =
            if output_only { self.s.missed_output_within(from, to) } else { self.s.incomplete_within(from, to) };
        let (verdict, detail) = judge(missed.as_deref());
        self.report(id, verdict, detail);
        if missed.is_none() {
            let (verdict, detail) = judge(Some(MISSED));
            self.unless_missed_on(from, to, output_only, verdict, detail);
        }
    }

    /// What the result just reported becomes if lspcheck turns out to have
    /// missed something between `from` and `to`; `detail` gives the reason
    /// as [`MISSED`]. Nothing, if that is the same verdict.
    fn unless_missed(&mut self, from: Duration, to: Duration, verdict: Verdict, detail: impl Into<String>) {
        self.unless_missed_on(from, to, false, verdict, detail);
    }

    fn unless_missed_on(
        &mut self,
        from: Duration,
        to: Duration,
        output_only: bool,
        verdict: Verdict,
        detail: impl Into<String>,
    ) {
        let r = self.results.last_mut().expect("just reported");
        if r.verdict != verdict {
            r.unless_missed =
                Some(Recheck::UnlessMissed { windows: vec![(from, to)], output_only, verdict, detail: detail.into() });
        }
    }

    fn pass_with(&mut self, id: &str, detail: impl Into<String>) {
        self.report(id, Verdict::Pass, detail);
    }

    fn fail(&mut self, id: &str, detail: impl Into<String>) {
        self.report(id, Verdict::Fail, detail);
    }

    fn cause(&mut self, code: &'static str) {
        let r = self.results.last_mut().expect("just reported");
        if r.verdict == Verdict::Fail {
            r.causes.insert(code.into());
        }
    }

    /// Record every method that supplied a failing position.
    fn method_causes(&mut self, methods: BTreeSet<&'static str>) {
        for method in methods {
            self.cause(method);
        }
    }

    /// Every cause D6 found in `replies`, however few its detail names.
    fn selection_causes(&mut self, replies: &[documents::SelectionReply]) {
        for code in replies.iter().flat_map(|r| &r.causes) {
            self.cause(code);
        }
    }

    fn cause_if_complete(&mut self, code: &'static str, from: Duration, to: Duration) {
        let r = self.results.last_mut().expect("just reported");
        r.pending_causes.push((code, from, to));
    }

    /// A failure because something expected never arrived, in reply to what
    /// lspcheck sent from `since` on.
    fn fail_absent(&mut self, id: &str, since: Duration, detail: impl Into<String>) {
        let waited = self.s.elapsed();
        self.fail(id, detail);
        self.results.last_mut().expect("just reported").absent_at.push((since, waited));
    }

    /// A failure because a reply lspcheck waited for from `since` to `waited`
    /// never arrived, judged before the session ended: what lspcheck only
    /// later finds it missed in that time still makes it inconclusive.
    fn fail_absent_between(&mut self, id: &str, since: Duration, waited: Duration, detail: impl Into<String>) {
        self.fail(id, detail);
        self.results.last_mut().expect("just reported").absent_at.push((since, waited));
    }

    /// The verdict for a call sent from `since` on that got no response: a
    /// failure when the request was delivered, and an error when lspcheck
    /// couldn't deliver it.
    fn fail_call(&mut self, id: &str, since: Duration, detail: impl Into<String>, e: &CallError) {
        match e {
            CallError::Wait(_) => self.fail_absent(id, since, detail),
            CallError::Write(_) => self.report(id, Verdict::Error, detail),
        }
    }

    /// Initializes the server and sends `initialized`.
    async fn initialize(&mut self) -> Result<Message, InitFailure> {
        let params = initialize_params(&self.root);
        self.initialize_with(params).await
    }

    /// Initializes the server with these params and sends `initialized`.
    async fn initialize_with(&mut self, params: Value) -> Result<Message, InitFailure> {
        let params = self.with_profile(params);
        let id = self.s.fresh_id();
        self.initialize_prepared(&id, params).await
    }

    async fn initialize_prepared(&mut self, id: &Id, params: Value) -> Result<Message, InitFailure> {
        let reply = self.initialize_reply(id, params).await?;
        self.announce_initialized().await.map_err(InitFailure::Blocked)?;
        Ok(reply)
    }

    /// Sends `initialize` and waits for its successful result, without
    /// sending `initialized`.
    async fn initialize_reply(&mut self, id: &Id, params: Value) -> Result<Message, InitFailure> {
        let t = self.cfg.startup_timeout;
        let offered = offered_encodings(&params);
        let dynamic = capabilities::dynamic_methods(&params["capabilities"]);
        let first = !std::mem::replace(&mut self.initialize_tried, true);
        let since = self.s.elapsed();
        let reply = self.s.call_with_id(id, "initialize", Some(params), t).await;
        if first && matches!(reply, Err(CallError::Wait(_))) {
            self.l2_unseen =
                Some(L2Unseen { id: id.clone(), offered: offered.clone(), since, until: self.s.elapsed() });
        }
        let reply = match reply {
            Ok(reply) => reply,
            Err(CallError::Wait(WaitError::Timeout)) => {
                return Err(InitFailure::Blocked(format!(
                    "no reply to initialize within {} s (--startup-timeout)",
                    seconds(t)
                )));
            }
            Err(CallError::Wait(WaitError::Closed)) => {
                return Err(InitFailure::Absent("the server closed stdout without replying to initialize".into()));
            }
            Err(e) => return Err(InitFailure::Blocked(format!("initialize: {e}"))),
        };
        match &reply.kind {
            Kind::Response { outcome: Outcome::Result(_), .. } => {}
            Kind::Response { outcome: outcome @ Outcome::Error { code: Some(_), message: Some(_), .. }, .. } => {
                // LSP lets a server refuse to initialize (InitializeError).
                return Err(InitFailure::Blocked(format!(
                    "the server refused to initialize with {}; it may need a workspace or settings lspcheck doesn't provide",
                    describe_outcome(outcome)
                )));
            }
            Kind::Response { outcome, .. } => {
                return Err(InitFailure::Violation(format!("initialize got {}", describe_outcome(outcome))));
            }
            _ => unreachable!("wait_response returns responses"),
        }
        if first && let Some(caps) = initialize_capabilities(&reply).filter(|c| c.is_object()) {
            self.l2_encoding = Some(judge_encoding(caps, &offered));
        }
        self.offered = offered;
        let since = self.s.answered_at(id).unwrap_or_else(|| self.s.elapsed());
        self.withdrawable = Withdrawable { since, dynamic };
        Ok(reply)
    }

    /// Sends `initialized`, and the profile's settings if it has any; why
    /// not, if lspcheck couldn't.
    async fn announce_initialized(&mut self) -> Result<(), String> {
        if let Err(e) = self.s.notify("initialized", Some(json!({}))).await {
            return Err(format!("initialized: {e}"));
        }
        // Some servers read their settings only this way, not by asking.
        if let Some(settings) = &self.cfg.configuration {
            let params = json!({"settings": settings});
            if let Err(e) = self.s.notify("workspace/didChangeConfiguration", Some(params)).await {
                return Err(format!("workspace/didChangeConfiguration: {e}"));
            }
        }
        Ok(())
    }
}

/// J4, L1 and L5 each require a well-formed error with a particular code.
fn unexpected_reply(m: &Message, expected: i64) -> Option<String> {
    answer_problem(m).or_else(|| match &m.kind {
        Kind::Response { outcome: Outcome::Error { code: Some(code), .. }, .. } if *code == expected => None,
        Kind::Response { outcome, .. } => Some(describe_outcome(outcome)),
        _ => unreachable!(),
    })
}

/// Initialize, probe, shutdown, exit: the path every client takes.
async fn lifecycle(ctx: &mut Ctx<'_>) {
    let since = ctx.s.elapsed();
    let params = ctx.with_profile(initialize_params(&ctx.root));
    let id = ctx.s.fresh_id();
    let reply = match ctx.initialize_reply(&id, params).await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why)) => return ctx.fail("L2", why),
        Err(InitFailure::Absent(why)) => return ctx.fail_absent("L2", since, why),
        Err(InitFailure::Blocked(why)) => return ctx.report("L2", Verdict::Error, why),
    };
    // The result is judged whether or not what follows it can be sent.
    let (verdict, detail) = judge_l2(&reply, &ctx.offered);
    ctx.report("L2", verdict, detail);
    if let Err(why) = ctx.announce_initialized().await {
        for id in ["J4", "L4", "L6"] {
            ctx.report(id, Verdict::Error, format!("not judged: couldn't send {why}"));
        }
        return;
    }

    let t = ctx.cfg.request_timeout;
    let mut j4 = result(ctx.scenario, "J4", Verdict::Pass, "");
    let mut wrong = Vec::new();
    let mut missing = Vec::new();
    let mut unsent = Vec::new();
    for (method, wrong_code, absent_code) in [
        ("lspcheck/unknownRequest", "plain:wrong-response", "plain:unanswered"),
        ("$/lspcheck/unknownRequest", "dollar:wrong-response", "dollar:unanswered"),
    ] {
        let sent = ctx.s.elapsed();
        let reply = ctx.s.call(method, Some(json!({})), t).await;
        let waited = ctx.s.elapsed();
        match reply {
            Ok(m) => {
                if let Some(why) = unexpected_reply(&m, codes::METHOD_NOT_FOUND) {
                    wrong.push(format!("{method}: {why} instead of MethodNotFound"));
                    j4.causes.insert(wrong_code.into());
                }
            }
            Err(e @ CallError::Wait(_)) => {
                missing.push((method, format!("{method}: {}", describe_call_error(&e, t))));
                j4.pending_causes.push((absent_code, sent, waited));
            }
            Err(e @ CallError::Write(_)) => unsent.push(format!("{method}: {}", describe_call_error(&e, t))),
        }
    }
    if !wrong.is_empty() || !missing.is_empty() {
        // Missed output can excuse a missing reply, never a wrong reply we saw.
        if wrong.is_empty() {
            j4.absent_at = j4.pending_causes.iter().map(|&(_, from, to)| (from, to)).collect();
            j4.absent_detail = Some(AbsentDetail::all(
                missing.iter().map(|(method, _)| (*method).to_string()).collect(),
                "no response came to request ".into(),
                String::new(),
                "request ".into(),
                String::new(),
            ));
        }
        let mut problems = wrong;
        problems.extend(missing.into_iter().map(|(_, detail)| detail));
        problems.extend(unsent);
        j4.verdict = Verdict::Fail;
        j4.detail = problems.join("; ");
    } else if !unsent.is_empty() {
        j4.verdict = Verdict::Error;
        j4.detail = unsent.join("; ");
    }
    ctx.results.push(j4);

    finish_startup(ctx).await;
    let since = ctx.s.elapsed();
    // L4's pass, once the server is seen running just before exit is sent.
    let pass = match ctx.s.call("shutdown", None, t).await {
        Ok(m) => match shutdown_problem(&m) {
            Some(why) => {
                ctx.fail("L4", why);
                ctx.cause("wrong-response");
                None
            }
            None => {
                // Time for a server that exits as it answers to be seen doing so.
                ctx.s.wait_exit(Instant::now() + Duration::from_millis(300)).await;
                Some(match &m.kind {
                    Kind::Response { outcome: outcome @ Outcome::Error { .. }, .. } => format!(
                        "shutdown returned {}, which LSP allows for an exception during shutdown, and the server kept running",
                        describe_outcome(outcome)
                    ),
                    _ => String::new(),
                })
            }
        },
        Err(e) => {
            // A closed output pipe alone cannot establish a premature exit.
            ctx.fail_call("L4", since, format!("shutdown: {}", describe_call_error(&e, t)), &e);
            return ctx.cause("unanswered");
        }
    };

    exit_after_shutdown(ctx, pass).await;
}

/// A valid shutdown reply passes L4 only if the server is still running.
/// A wrong reply has already failed L4, whatever happens next.
async fn exit_after_shutdown(ctx: &mut Ctx<'_>, pass: Option<String>) {
    if !ctx.s.is_alive() {
        // is_alive also returns false if the process could not be inspected.
        let Some(status) = ctx.s.wait_exit(Instant::now()).await else {
            let why = "lspcheck couldn't tell whether the server was still running after shutdown";
            if pass.is_some() {
                ctx.report("L4", Verdict::Error, why);
            }
            return ctx.report("L6", Verdict::Error, format!("exit was not sent because {why}"));
        };
        if pass.is_some() {
            let how = session::describe_status(status);
            ctx.fail("L4", format!("the server exited with {how} after replying to shutdown, before exit"));
            ctx.cause("premature-exit");
        }
        return ctx.report("L6", Verdict::NotExercised, "the server exited before exit was sent (see L4)");
    }
    if let Some(pass) = pass {
        ctx.pass_with("L4", pass);
    }
    if let Err(e) = ctx.s.notify("exit", None).await {
        return ctx.report("L6", Verdict::Error, format!("could not send exit: {e}"));
    }
    judge_exit(ctx, "L6", 0).await;
}

/// Answers what the server asks for after `initialized`, for a moment, before
/// a `shutdown` whose aftermath is judged. A server may ask one thing after
/// another, and one that exits when an answer reaches it after `shutdown`
/// would otherwise get a verdict that depends on lspcheck's timing.
async fn finish_startup(ctx: &mut Ctx<'_>) {
    ctx.s.serve_for(ctx.cfg.startup_settle).await;
}

/// Why a reply to `shutdown` breaks L4, if it does. LSP's result is null,
/// or an error "in case an exception happens during shutdown": one well
/// formed by J5's rules, and not MethodNotFound, since every server must
/// implement `shutdown`.
fn shutdown_problem(m: &Message) -> Option<String> {
    if let Some(why) = answer_problem(m) {
        return Some(format!("shutdown got {why}"));
    }
    match &m.kind {
        Kind::Response { outcome: Outcome::Result(Value::Null), .. } => None,
        Kind::Response { outcome: outcome @ Outcome::Error { code: Some(codes::METHOD_NOT_FOUND), .. }, .. } => {
            Some(format!("shutdown returned {}, but every server must implement shutdown", describe_outcome(outcome)))
        }
        Kind::Response { outcome: Outcome::Error { .. }, .. } => None,
        Kind::Response { outcome, .. } => Some(format!("shutdown returned {}, not null", describe_outcome(outcome))),
        _ => unreachable!("wait_response returns responses"),
    }
}

/// Concurrent requests, then notifications that must not be answered.
async fn json_rpc(ctx: &mut Ctx<'_>) {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        ctx.report("J6", Verdict::Error, format!("initialize didn't succeed: {why}"));
        ctx.j3_exercise = Some((Verdict::Error, format!("initialize didn't succeed: {why}")));
        return;
    }
    let t = ctx.cfg.request_timeout;
    check_j6(ctx, t).await;
    // J3 is judged across every scenario with well-formed input; this dedicated
    // exercise is what guarantees unknown and $/ notifications were sent.
    ctx.j3_exercise = Some(check_j3(ctx, t).await);

    // Leave politely so the server isn't killed mid-thought.
    if ctx.s.call("shutdown", None, t).await.is_ok() {
        let _ = ctx.s.notify("exit", None).await;
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
}

fn is_parse_error(m: &Message) -> bool {
    matches!(&m.kind, Kind::Response { id: Id::Null, outcome: Outcome::Error { code: Some(codes::PARSE_ERROR), .. } })
}

/// Why an unmatched response read after the non-JSON body breaks R1, if it
/// does. The body has no id, so only a response with id null can answer it;
/// one with another id is a duplicate or unasked reply, which is J2's rule.
fn unexpected_after_non_json(m: &Message) -> Option<String> {
    let Kind::Response { id: Id::Null, outcome } = &m.kind else { return None };
    (!is_parse_error(m)).then(|| {
        format!(
            "after the non-JSON body, an unmatched response with id null wasn't ParseError (-32700): {}",
            describe_outcome(outcome)
        )
    })
}

/// Sends a non-JSON body as a complete frame, then checks a fresh request to
/// show the server kept serving.
async fn not_json(ctx: &mut Ctx<'_>) {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        ctx.report("R1", Verdict::Error, format!("initialize didn't succeed: {why}"));
        return;
    }

    let since = ctx.s.elapsed();
    let body = b"lspcheck: this body is not JSON {";
    if let Err(error) = ctx.s.write_raw(&transport::encode(body)).await {
        ctx.report("R1", Verdict::Error, format!("couldn't send a complete non-JSON frame: {error}"));
        leave(ctx).await;
        return;
    }

    let id = ctx.s.fresh_id();
    let t = ctx.cfg.request_timeout;
    let probed = ctx.s.elapsed();
    let reply = ctx.s.call_with_id(&id, PROBE, Some(json!({})), t).await;
    let to = ctx.s.elapsed();
    // A pipe can close before the process's exit status is available. Wait
    // before shutdown so only an unprompted exit can establish a failure.
    let status = if reply.is_err() { ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await } else { None };
    // A reply to the body may come late: what is read until lspcheck sends
    // exit counts, though the plain request had to be answered by `to`. Only
    // what was read before lspcheck began writing shutdown, once it had
    // answered what the server asked meanwhile, is surely not about shutdown.
    let (began, replies_until) = leave_timed(ctx).await;
    let shutdown_at = began.unwrap_or(replies_until);
    let s = &ctx.s;
    let messages: Vec<_> =
        s.unmatched_indices(since).map(|i| &s.messages[i]).filter(|(at, _)| *at <= replies_until).collect();
    let parse_errors = messages.iter().filter(|(_, message)| is_parse_error(message)).count();
    let (unexpected, unclear): (Vec<_>, Vec<_>) = messages
        .iter()
        .filter_map(|(at, message)| unexpected_after_non_json(message).map(|why| (*at < shutdown_at, why)))
        .partition(|(before, _)| *before);
    let unexpected: Vec<String> = unexpected.into_iter().map(|(_, why)| why).collect();
    let unclear: Vec<String> = unclear.into_iter().map(|(_, why)| why).collect();

    if !unexpected.is_empty() {
        let detail = unexpected.join("; ");
        ctx.report_judged("R1", since, shutdown_at, |missed| {
            (Verdict::Fail, format!("{detail}{}", missed.map_or(String::new(), |why| format!("; {why}"))))
        });
        ctx.cause("wrong-response");
        // The wrong response stands whatever lspcheck missed, but losing the
        // plain request's answer is a second failure only on the terms it
        // would be alone: complete evidence if the request was delivered, an
        // observed exit if it wasn't.
        match (reply, status) {
            (Err(CallError::Wait(_)), Some(_)) => ctx.cause_if_complete("server-exit", probed, to),
            (Err(CallError::Wait(_)), None) => ctx.cause_if_complete("unanswered", probed, to),
            (Err(CallError::Write(_)), Some(_)) => ctx.cause("server-exit"),
            (Err(CallError::Write(_)), None) | (Ok(_), _) => {}
        }
        return;
    }

    match (reply, status) {
        (Ok(_), _) => ctx.report_judged("R1", since, replies_until, |missed| {
            if !unclear.is_empty() {
                (
                    Verdict::Error,
                    format!(
                        "inconclusive: {}, read after lspcheck wrote shutdown, so it may answer shutdown rather than the body{}",
                        unclear.join("; "),
                        missed.map_or(String::new(), |why| format!("; {why}"))
                    ),
                )
            } else if let Some(why) = missed {
                (Verdict::Error, format!("inconclusive because {why}"))
            } else if parse_errors > 0 {
                (
                    Verdict::Pass,
                    format!(
                        "the server returned {parse_errors} ParseError (-32700) response(s) with id null and answered a later plain request"
                    ),
                )
            } else {
                (Verdict::Pass, "the server ignored the non-JSON body and answered a later plain request".into())
            }
        }),
        (Err(error), Some(status)) => {
            let detail = format!(
                "the server exited with {} after the non-JSON body and did not answer the plain request",
                session::describe_status(status)
            );
            // A delivered plain request's answer may be in output lspcheck
            // couldn't read while it waited, so keep that window.
            match error {
                CallError::Wait(_) => ctx.fail_absent_between("R1", probed, to, detail),
                CallError::Write(_) => ctx.fail("R1", detail),
            }
            ctx.cause("server-exit");
        }
        (Err(error), None) => {
            let detail = format!(
                "the server didn't answer a plain request after the non-JSON body ({})",
                describe_call_error(&error, t)
            );
            match error {
                CallError::Wait(_) => {
                    ctx.fail_absent_between("R1", probed, to, detail);
                    ctx.cause("unanswered");
                }
                CallError::Write(_) => ctx.report("R1", Verdict::Error, detail),
            }
        }
    }
}

/// R4's probes and their public cause codes. The comparator accepts only
/// these names, never a request or response id from a report.
pub(crate) static ODD_REQUEST_IDS: std::sync::LazyLock<[(Id, &str); 8]> = std::sync::LazyLock::new(|| {
    [
        (Id::int(0), "zero"),
        (Id::int(-1), "minus-one"),
        (Id::int(i32::MAX.into()), "max-integer"),
        (Id::int(i32::MIN.into()), "min-integer"),
        (Id::Str(String::new()), "empty-string"),
        (Id::Str("a".repeat(1000)), "long-string"),
        (Id::Str("é中😀𝄞".into()), "non-ascii-string"),
        (Id::Str("7".into()), "numeric-string"),
    ]
});

fn describe_odd_id(id: &Id) -> String {
    match id {
        Id::Str(value) if value.chars().count() > 40 => {
            let prefix: String = value.chars().take(20).collect();
            format!("{} ({} characters)", Id::Str(prefix + "…"), value.chars().count())
        }
        _ => id.to_string(),
    }
}

/// One-at-a-time probes for valid request ids outside the usual positive range.
/// Returns whether initialize succeeded, so the scenario can end gracefully.
async fn odd_ids(ctx: &mut Ctx<'_>) -> bool {
    let ids = &*ODD_REQUEST_IDS;
    for (id, _) in ids {
        // Keep initialize's random id and every later generated id clear of
        // the values this scenario deliberately sends.
        ctx.s.reserve_id(id.clone());
    }
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        ctx.report("R4", Verdict::Error, format!("initialize didn't succeed: {why}"));
        return false;
    }

    let t = ctx.cfg.request_timeout;
    let started = ctx.s.elapsed();
    let mut missing = Vec::new();
    let mut undelivered = Vec::new();
    let mut missing_causes = Vec::new();
    // Unanswered ids that got a message with the id but no outcome.
    let mut outcomeless_ids = Vec::new();
    // The answers lspcheck took, by index: one read after a message with the
    // id but no outcome is unmatched in the session, but isn't a mangled id.
    let mut answers = Vec::new();
    let mut stopped = None;
    for (index, (id, cause)) in ids.iter().enumerate() {
        let sent = ctx.s.elapsed();
        let answer = call_for_answer(&mut ctx.s, id, t).await;
        match answer {
            Ok(i) => answers.push(i),
            Err(CallError::Wait(error)) => {
                missing.push(describe_odd_id(id));
                missing_causes.push((*cause, sent, ctx.s.elapsed()));
                if outcomeless(&ctx.s, id).is_some() {
                    outcomeless_ids.push(describe_odd_id(id));
                }
                if error == WaitError::Closed {
                    stopped = match ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await {
                        Some(status) => Some(format!("the server exited with {}", session::describe_status(status))),
                        None if !ctx.s.is_alive() => Some("the server exited".into()),
                        None => Some("the server closed its stdout".into()),
                    };
                    undelivered.extend(ids[index + 1..].iter().map(|(id, _)| describe_odd_id(id)));
                    break;
                }
            }
            Err(CallError::Write(error)) => {
                undelivered.extend(ids[index..].iter().map(|(id, _)| describe_odd_id(id)));
                stopped = ctx
                    .s
                    .wait_exit(Instant::now() + ctx.cfg.exit_timeout)
                    .await
                    .map(|status| format!("the server exited with {}", session::describe_status(status)));
                if stopped.is_none() && !ctx.s.is_alive() {
                    stopped = Some("the server exited".into());
                }
                if missing.is_empty() {
                    // This request was not delivered, so it cannot establish a
                    // protocol failure even if an earlier response was slow.
                    ctx.report(
                        "R4",
                        Verdict::Error,
                        format!("lspcheck couldn't deliver request id {}: {error}", describe_odd_id(id)),
                    );
                    return true;
                }
                break;
            }
        }
    }

    // An answer taken after a message with the id but no outcome carries its
    // request's exact id (J2 and J5 judge the pair), so it isn't a mangled
    // id; any other unmatched response with that id may be.
    let unexpected: Vec<Id> = ctx
        .s
        .unmatched_indices(started)
        .filter(|i| !answers.contains(i))
        .filter_map(|i| ctx.s.messages[i].1.response_id().cloned())
        .collect();
    if !missing.is_empty() {
        let (before, after) = ("delivered request id(s) ", " got no response with the exact id");
        let mut tail = String::new();
        if !unexpected.is_empty() {
            let ids = unexpected.iter().map(describe_odd_id).collect::<Vec<_>>().join(", ");
            tail.push_str(&format!("; response id(s) {ids} arrived meanwhile (likely id mangling)"));
        }
        if !outcomeless_ids.is_empty() {
            tail.push_str(&format!(
                "; id(s) {} got only a message with the id but no well-formed \"result\" or \"error\" (see J5)",
                outcomeless_ids.join(", ")
            ));
        }
        if let Some(why) = stopped {
            tail.push_str(&format!("; {why}"));
        }
        if !undelivered.is_empty() {
            tail.push_str(&format!("; couldn't send the remaining id(s) {}", undelivered.join(", ")));
        }
        ctx.fail("R4", format!("{before}{}{after}{tail}", missing.join(", ")));
        let r = ctx.results.last_mut().expect("just reported");
        // Settle the detail and each cause against the same wait. A skipped
        // frame can excuse one id even when another still fails R4.
        r.absent_at = missing_causes.iter().map(|&(_, from, to)| (from, to)).collect();
        r.pending_causes = missing_causes;
        r.absent_detail = Some(AbsentDetail::all(missing, before.into(), after.into(), "id(s) ".into(), tail));
        return true;
    }
    if !undelivered.is_empty() {
        ctx.report("R4", Verdict::Error, format!("lspcheck couldn't deliver request id(s) {}", undelivered.join(", ")));
        return true;
    }
    ctx.pass_with("R4", format!("all {} requests got responses with their exact ids", ids.len()));
    true
}

/// Four requests written before any reply is read: each must be answered with
/// its exact id, in any order.
async fn check_j6(ctx: &mut Ctx<'_>, t: Duration) {
    let started = ctx.s.elapsed();
    // Two numeric ids and two string ids. The digit string catches a server
    // that turns numeric strings into numbers; the other catches the rest.
    let digit = format!("{:06}", session::random_u64() % 1_000_000);
    let text = format!("lspcheck-{}", session::random_u64() % 1_000_000_000);
    let ids = [ctx.s.fresh_id(), ctx.s.fresh_id(), Id::Str(digit), Id::Str(text)];
    let bodies: Vec<Vec<u8>> = ids
        .iter()
        .map(|id| {
            let body =
                serde_json::to_vec(&message::request(id, PROBE, Some(json!({})))).expect("JSON values serialize");
            transport::encode(&body)
        })
        .collect();
    // One deadline covers registering, writing and waiting for all four.
    let deadline = Instant::now() + t;
    for (i, id) in ids.iter().enumerate() {
        if let Err(e) = ctx.s.begin_request(id, PROBE, deadline).await {
            ids[..i].iter().for_each(|id| ctx.s.abort_request(id));
            return ctx.report("J6", Verdict::Error, format!("lspcheck couldn't register a request: {e}"));
        }
    }
    // The requests written whole, and why the rest couldn't be.
    let mut delivered = ids.len();
    let mut send_failure = None;
    for (i, body) in bodies.iter().enumerate() {
        // The shared deadline, not a fresh write timeout: a write that can't
        // finish by then is an error like any other, and the time left to
        // wait for the replies mustn't shrink with every write.
        if let Err(e) = ctx.s.write_split(body, &[], Duration::ZERO, deadline).await {
            // The server may have seen part of the failed write, so those ids
            // are aborted; the earlier, whole ones stay outstanding.
            ids[i..].iter().for_each(|id| ctx.s.abort_request(id));
            delivered = i;
            send_failure = Some(SendFailure {
                why: if i == 0 {
                    format!("lspcheck couldn't send a request: {e}")
                } else {
                    format!("lspcheck couldn't send the rest: {e}")
                },
                stdin_closed: matches!(e, WriteError::Closed),
            });
            break;
        }
    }

    // The delivered requests are still owed a reply: one that goes
    // unanswered is a failure seen, whatever happened to the rest (a server
    // that exits on a string id may close its stdin before the next write).
    // That holds only when the server closed its stdin: a write that timed
    // out used up the deadline, so replies to the delivered requests may be
    // on their way, or read and not yet looked at (`j6_outcome` makes that
    // an error, so there's nothing to wait for).
    let mut missing = Vec::new();
    let mut closed = false;
    let judge_delivered = send_failure.as_ref().is_none_or(|f| f.stdin_closed);
    if send_failure.is_some() && judge_delivered {
        // Replies already read count even if the deadline has passed.
        ctx.s.take_in();
    }
    for id in ids[..delivered].iter().filter(|_| judge_delivered) {
        match ctx.s.wait_response(id, deadline).await {
            Ok(_) => {}
            Err(WaitError::Timeout) => missing.push(id.clone()),
            Err(WaitError::Closed) => {
                // `wait_response` answers from `self.answers` first, so it
                // still finds replies already read; the rest are checked
                // too, since the closed stream can't have carried them.
                missing.push(id.clone());
                closed = true;
            }
        }
    }
    let unasked = ctx.s.unmatched_ids(started);
    match j6_outcome(delivered, &missing, closed, send_failure.as_ref(), &unasked) {
        J6Outcome::Pass => ctx.pass("J6"),
        J6Outcome::Error(why) => ctx.report("J6", Verdict::Error, why),
        J6Outcome::Absent(detail) => ctx.fail_absent("J6", started, detail),
    }
}

/// J6's verdict once the waits are over.
#[derive(Debug, PartialEq)]
enum J6Outcome {
    Pass,
    Error(String),
    /// Replies that didn't come: a failure, unless missed evidence could have
    /// held them (`fail_absent` decides).
    Absent(String),
}

/// Why some of J6's requests couldn't be written.
struct SendFailure {
    why: String,
    /// The server had closed its stdin (rather than the write timing out or
    /// failing otherwise).
    stdin_closed: bool,
}

/// J6's verdict from what was delivered and answered. A delivered request
/// that went unanswered is a failure seen, even when the rest couldn't be
/// sent because the server closed its stdin: a server that exits on a string
/// id may do that before lspcheck's next write, or after it, and the verdict
/// mustn't depend on which. A write that timed out or failed otherwise makes
/// J6 an error whatever the replies (the deadline was spent writing, so the
/// replies weren't waited for), as does a request lspcheck couldn't send when
/// every delivered one was answered.
fn j6_outcome(
    delivered: usize,
    missing: &[Id],
    closed: bool,
    send_failure: Option<&SendFailure>,
    unasked: &[Id],
) -> J6Outcome {
    if let Some(f) = send_failure
        && (missing.is_empty() || !f.stdin_closed)
    {
        let why = &f.why;
        return J6Outcome::Error(if delivered == 0 {
            why.clone()
        } else if !f.stdin_closed {
            format!("{why}; the replies to the {delivered} request(s) delivered before it weren't waited for")
        } else {
            format!("{why}; the {delivered} request(s) delivered before it were answered")
        });
    }
    if missing.is_empty() {
        return J6Outcome::Pass;
    }
    let list: Vec<String> = missing.iter().map(Id::to_string).collect();
    let mut detail = format!(
        "{} of {} concurrent requests delivered were not answered with their id: {}",
        missing.len(),
        delivered,
        list.join(", ")
    );
    if closed {
        detail.push_str(" (the server closed its stdout)");
    }
    if let Some(f) = send_failure {
        detail.push_str(&format!("; {}", f.why));
    }
    if !unasked.is_empty() {
        let list: Vec<String> = unasked.iter().map(Id::to_string).collect();
        detail.push_str(&format!("; meanwhile responses with unmatched ids arrived: {}", list.join(", ")));
    }
    J6Outcome::Absent(detail)
}

/// Two unknown notifications, then two probes: nothing must answer the
/// notifications. The second probe's reply ends the window, so a late reply
/// still counts. This is the guaranteed exercise behind J3's cross-scenario
/// verdict, so it returns rather than reports.
async fn check_j3(ctx: &mut Ctx<'_>, t: Duration) -> (Verdict, String) {
    const UNKNOWN: [&str; 2] = ["lspcheck/unknownNotification", "$/lspcheck/unknownNotification"];
    let before = ctx.s.messages.len();
    let from = ctx.s.elapsed();
    for method in UNKNOWN {
        if let Err(e) = ctx.s.notify(method, Some(json!({}))).await {
            return (Verdict::Error, format!("lspcheck couldn't send {method}: {e}"));
        }
    }
    // A reply could still be coming after a probe fails, so keep what was
    // already read: a reply seen there is a failure either way.
    let mut probe_error = None;
    for _ in 0..2 {
        if let Err(e) = ctx.s.call(PROBE, Some(json!({})), t).await {
            probe_error = Some(e);
            break;
        }
    }
    // The second probe's answer, or where lspcheck gave up waiting for it,
    // ends the window.
    let to = ctx.s.elapsed();
    let replies: Vec<String> = ctx.s.messages[before..].iter().filter_map(|(_, m)| reply_to_notification(m)).collect();
    if !replies.is_empty() {
        let more = replies.len() - 1;
        let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
        return (Verdict::Fail, format!("a notification was answered with {}{tail}", replies[0]));
    }
    if let Some(e) = probe_error {
        return (Verdict::Error, format!("couldn't tell: the server stopped answering ({e})"));
    }
    // A frame skipped or unreadable in the window could have been the reply.
    match ctx.s.incomplete_within(from, to) {
        Some(why) => {
            (Verdict::Error, format!("inconclusive, because {why}: it may have held a reply to a notification"))
        }
        None => (Verdict::Pass, String::new()),
    }
}

/// Whether a message is a response where a notification's reply would be, and
/// how to describe it.
fn reply_to_notification(m: &Message) -> Option<String> {
    match &m.kind {
        Kind::Response { id: Id::Null, outcome } => {
            Some(format!("a response with id null ({})", describe_outcome(outcome)))
        }
        Kind::Invalid(_)
            if (m.value.get("result").is_some() || m.value.get("error").is_some())
                && m.value.get("id").is_none_or(Value::is_null) =>
        {
            Some(format!("a response without an id: {}", session::preview(m.value.to_string().as_bytes())))
        }
        _ => None,
    }
}

/// A notification and a request before initialize.
async fn pre_initialize(ctx: &mut Ctx<'_>) {
    let t = ctx.cfg.request_timeout;
    let before = ctx.s.messages.len();
    let notified = ctx.s.elapsed();
    if let Err(e) = ctx.s.notify("workspace/didChangeConfiguration", Some(json!({"settings": {}}))).await {
        ctx.report("L1", Verdict::Error, format!("could not send a notification: {e}"));
        return;
    }
    let since = ctx.s.elapsed();
    let request = ctx.s.call("workspace/symbol", Some(json!({"query": ""})), t).await;
    // When lspcheck stopped waiting for the answer: only what it missed
    // before then could explain a missing answer.
    let waited = ctx.s.elapsed();
    // A reply to the notification can come after the request's answer, so
    // look at everything read until the answer to initialize, before
    // `initialized` and the profile's settings are sent.
    let params = ctx.with_profile(initialize_params(&ctx.root));
    let id = ctx.s.fresh_id();
    let init = ctx.initialize_reply(&id, params).await;
    // The window ends where the answer was in the stream, not when it was
    // taken in: by then the reader may already be in the frames after it.
    let looked = ctx.s.answered_at(&id).unwrap_or_else(|| ctx.s.elapsed());
    let read = ctx.s.messages.len();
    let init = match init {
        Ok(reply) => ctx.announce_initialized().await.map(|()| reply).map_err(InitFailure::Blocked),
        Err(e) => Err(e),
    };
    let reply = ctx.s.messages[before..read].iter().filter(|(at, _)| *at <= looked).find_map(|(_, x)| match &x.kind {
        Kind::Response { id, outcome } if !ctx.s.sent(id) => {
            Some(format!("{} with id {id}", describe_outcome(outcome)))
        }
        Kind::Invalid(_) if x.value.get("result").is_some() || x.value.get("error").is_some() => {
            Some(format!("a response without an id: {}", session::preview(x.value.to_string().as_bytes())))
        }
        _ => None,
    });
    let replied = reply.map(|r| format!("a notification sent before initialize got a reply: {r}"));
    match &request {
        Ok(m) => {
            let wrong = unexpected_reply(m, codes::SERVER_NOT_INITIALIZED)
                .map(|why| format!("got {why} instead of ServerNotInitialized"));
            if wrong.is_none() && replied.is_none() {
                // That the notification went unanswered rests on everything
                // the server wrote until the answer to initialize.
                ctx.report_judged_output("L1", notified, looked, |missed| match missed {
                    Some(why) => (
                        Verdict::Error,
                        format!(
                            "inconclusive: the request got ServerNotInitialized, but the notification may have been answered unseen, because {why}"
                        ),
                    ),
                    None => (Verdict::Pass, String::new()),
                });
            } else {
                let problems: Vec<_> = wrong.iter().chain(&replied).map(String::as_str).collect();
                ctx.fail("L1", problems.join("; "));
                if wrong.is_some() {
                    ctx.cause("wrong-response");
                }
            }
        }
        Err(e) => {
            let why = describe_call_error(e, t);
            if let Some(reply) = &replied {
                // The notification reply stands even if the request's
                // answer might have been missed or the write failed.
                ctx.fail("L1", format!("{reply}; the request got {why}"));
                if matches!(e, CallError::Wait(_)) {
                    ctx.cause_if_complete("unanswered", since, waited);
                }
            } else if matches!(e, CallError::Wait(_)) {
                ctx.fail_absent_between("L1", since, waited, why);
                ctx.cause("unanswered");
            } else {
                ctx.report("L1", Verdict::Error, why);
            }
        }
    }
    if replied.is_some() {
        ctx.cause("notification-reply");
    }
    // Leave politely so the server isn't killed mid-thought.
    if init.is_ok() {
        let _ = ctx.s.call("shutdown", None, t).await;
        let _ = ctx.s.notify("exit", None).await;
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
}

/// A second initialize. Returns whether the server can still be asked to shut
/// down: not once it stopped answering.
async fn after_initialize(ctx: &mut Ctx<'_>) -> bool {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        ctx.report("L3", Verdict::Error, format!("initialize didn't succeed: {why}"));
        return false;
    }
    let t = ctx.cfg.request_timeout;
    // Whether the server answers a plain request, so that whether it still
    // does after the second initialize means something.
    let answers = ctx.s.call(PROBE, Some(json!({})), t).await.is_ok();

    let mut serving = true;
    let since = ctx.s.elapsed();
    let params = ctx.with_profile(initialize_params(&ctx.root));
    match ctx.s.call("initialize", Some(params), t).await {
        Ok(m) => {
            if let Some(why) = answer_problem(&m) {
                ctx.fail("L3", format!("a second initialize got {why} instead of a well-formed error"));
                ctx.cause("initialize:wrong-response");
            } else {
                match &m.kind {
                    Kind::Response { outcome: Outcome::Error { code: Some(_), .. }, .. } => {
                        if !answers {
                            ctx.pass_with(
                                "L3",
                                "whether it keeps serving wasn't checked: it didn't answer a plain request before either",
                            );
                        } else {
                            let since = ctx.s.elapsed();
                            match ctx.s.call(PROBE, Some(json!({})), t).await {
                                Ok(_) => ctx.pass("L3"),
                                Err(e) => {
                                    serving = false;
                                    let why = format!(
                                        "after the error for the second initialize, a plain request went unanswered ({})",
                                        describe_call_error(&e, t)
                                    );
                                    ctx.fail_call("L3", since, why, &e);
                                    ctx.cause("probe:unanswered");
                                }
                            }
                        }
                    }
                    Kind::Response { outcome, .. } => {
                        ctx.fail(
                            "L3",
                            format!("a second initialize got {} instead of an error", describe_outcome(outcome)),
                        );
                        ctx.cause("initialize:wrong-response");
                    }
                    _ => unreachable!(),
                }
            }
        }
        Err(e) => {
            serving = false;
            ctx.fail_call(
                "L3",
                since,
                format!("a second initialize went unanswered ({})", describe_call_error(&e, t)),
                &e,
            );
            ctx.cause("initialize:unanswered");
        }
    }

    serving
}

/// A request after shutdown, in a process of its own: the second initialize
/// L3 sends breaks the protocol, so how a server takes it must not decide L5.
async fn after_shutdown(ctx: &mut Ctx<'_>) {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        return ctx.report("L5", Verdict::Error, format!("initialize didn't succeed: {why}"));
    }
    let t = ctx.cfg.request_timeout;
    // Lets the server finish with `initialized` before `shutdown`. Its answer
    // decides nothing.
    let _ = ctx.s.call(PROBE, Some(json!({})), t).await;
    finish_startup(ctx).await;
    if let Err(e) = ctx.s.call("shutdown", None, t).await {
        return ctx.report("L5", Verdict::Error, format!("shutdown: {}", describe_call_error(&e, t)));
    }
    // Time for a server that exits as it answers `shutdown` to be seen doing
    // so: L5 is then not exercised, not failed by a request it can no longer
    // answer.
    ctx.s.wait_exit(Instant::now() + Duration::from_millis(300)).await;
    if !ctx.s.is_alive() {
        return ctx.report("L5", Verdict::NotExercised, "the server exited after shutdown, before exit (see L4)");
    }
    let since = ctx.s.elapsed();
    match ctx.s.call("workspace/symbol", Some(json!({"query": ""})), t).await {
        Ok(m) => {
            if let Some(why) = unexpected_reply(&m, codes::INVALID_REQUEST) {
                ctx.fail("L5", format!("a request after shutdown got {why} instead of InvalidRequest"));
                ctx.cause("wrong-response");
            } else {
                ctx.pass("L5");
            }
        }
        Err(e) => {
            ctx.fail_call(
                "L5",
                since,
                format!("a request after shutdown went unanswered ({})", describe_call_error(&e, t)),
                &e,
            );
            ctx.cause("unanswered");
        }
    }
    if ctx.s.notify("exit", None).await.is_ok() {
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
}

/// The capabilities object from a successful initialize result.
fn initialize_capabilities(reply: &Message) -> Option<&Value> {
    let Kind::Response { outcome: Outcome::Result(result), .. } = &reply.kind else { return None };
    result.get("capabilities")
}

/// Whether the initialize result advertises `workspaceSymbolProvider`.
fn advertises_symbol(reply: &Message) -> bool {
    initialize_capabilities(reply).is_some_and(|caps| advertises(caps, "workspaceSymbolProvider"))
}

/// Tries one deliberately wrongly typed request for the first supported
/// capability, then checks that the server still answers a plain request.
/// Returns whether initialize succeeded, so the scenario can end gracefully.
async fn wrong_params(ctx: &mut Ctx<'_>) -> bool {
    const LOOKED_FOR: &str = "hoverProvider, definitionProvider, documentSymbolProvider and workspaceSymbolProvider";
    let reply = match ctx.initialize().await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            ctx.report("R2", Verdict::Error, format!("initialize didn't succeed: {why}"));
            return false;
        }
    };
    let Some(caps) = initialize_capabilities(&reply) else {
        ctx.report(
            "R2",
            Verdict::NotExercised,
            format!("initialize had no capabilities object; looked for {LOOKED_FOR}"),
        );
        return true;
    };
    let Some((capability, method)) = [
        ("hoverProvider", "textDocument/hover"),
        ("definitionProvider", "textDocument/definition"),
        ("documentSymbolProvider", "textDocument/documentSymbol"),
        ("workspaceSymbolProvider", "workspace/symbol"),
    ]
    .into_iter()
    .find(|(capability, _)| advertises(caps, capability)) else {
        ctx.report("R2", Verdict::NotExercised, format!("none of {LOOKED_FOR} was advertised"));
        return true;
    };
    let params = match method {
        "textDocument/hover" | "textDocument/definition" => {
            json!({"textDocument": 42, "position": "start"})
        }
        "textDocument/documentSymbol" => json!({"textDocument": 42}),
        "workspace/symbol" => json!({"query": 42}),
        _ => unreachable!("only the advertised R2 methods are selected"),
    };
    let t = ctx.cfg.request_timeout;
    let sent = ctx.s.elapsed();
    let response = match ctx.s.call(method, Some(params), t).await {
        Ok(response) => response,
        Err(error) => {
            ctx.fail_call(
                "R2",
                sent,
                format!("{method} with wrongly typed params: {}", describe_call_error(&error, t)),
                &error,
            );
            if let CallError::Wait(reason) = error {
                // An exit status can lag behind a closed pipe. Conversely,
                // a child may keep stdout open after the server exits.
                // On timeout only check for an already available status.
                let grace = if reason == WaitError::Closed { ctx.cfg.exit_timeout } else { Duration::ZERO };
                let exited = ctx.s.wait_exit(Instant::now() + grace).await.is_some();
                ctx.cause(if exited { "params:server-exit" } else { "params:unanswered" });
            }
            return true;
        }
    };
    if let Some(why) = envelope_problem(&response) {
        ctx.fail("R2", format!("{method} returned a malformed response instead of an error: {why}"));
        ctx.cause("params:malformed-response");
        return true;
    }
    let error = match &response.kind {
        Kind::Response { outcome: Outcome::Error { code: Some(codes::INVALID_PARAMS), .. }, .. } => {
            format!("InvalidParams ({})", codes::INVALID_PARAMS)
        }
        Kind::Response { outcome: Outcome::Error { code: Some(code), .. }, .. } => {
            format!("error {code}, not InvalidParams (which is preferred)")
        }
        Kind::Response { outcome: Outcome::Result(value), .. } => {
            ctx.fail(
                "R2",
                format!(
                    "{method} returned a result for parameters of the wrong types: {}",
                    session::preview(value.to_string().as_bytes())
                ),
            );
            ctx.cause("params:unexpected-result");
            return true;
        }
        _ => unreachable!("a well-formed response has a result or an integer error code"),
    };

    match back_in_step_result(ctx, "the wrongly typed request").await {
        Ok(()) => {
            ctx.pass_with("R2", format!("{method} ({capability}) returned {error}; a plain request was answered"))
        }
        Err(StepFailure::Exited { why, window }) => {
            let detail = format!("{method} returned {error}; {why}");
            if let Some((since, waited)) = window {
                ctx.fail_absent_between("R2", since, waited, detail);
            } else {
                ctx.fail("R2", detail);
            }
            ctx.cause("probe:server-exit");
        }
        Err(StepFailure::Unanswered { detail, since }) => {
            ctx.fail_absent("R2", since, format!("{method} returned {error}; {detail}"));
            // back_in_step_result already waited on a closed pipe. Check
            // for an exit even if a child kept the pipe open until timeout.
            let exited = ctx.s.wait_exit(Instant::now()).await.is_some();
            ctx.cause(if exited { "probe:server-exit" } else { "probe:unanswered" });
        }
        Err(StepFailure::Unsent(why)) => ctx.report("R2", Verdict::Error, format!("{method} returned {error}; {why}")),
    }
    true
}

fn large_document(mib: usize) -> Result<String, String> {
    const LINE_BYTES: usize = 80;
    const WORDS: &[&str] = &[
        "protocol",
        "diagnostic",
        "workspace",
        "document",
        "position",
        "request",
        "response",
        "language",
        "server",
        "client",
        "symbol",
        "encoding",
        "range",
        "change",
        "version",
        "method",
        "result",
        "error",
        "stream",
        "syntax",
        "parser",
        "buffer",
        "feature",
        "module",
        "source",
        "token",
        "project",
        "compile",
        "inspect",
        "resolve",
        "thread",
        "signal",
    ];
    let bytes =
        mib.checked_mul(1024 * 1024).ok_or_else(|| "the requested document size overflows usize".to_string())?;
    let mut text = String::new();
    text.try_reserve_exact(bytes).map_err(|error| format!("couldn't allocate a {mib} MiB document: {error}"))?;
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    while text.len() < bytes {
        let line_start = text.len();
        let line_end = line_start.saturating_add(LINE_BYTES).min(bytes);
        while text.len() + 1 < line_end {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let word = WORDS[(state as usize) % WORDS.len()];
            if text.len() > line_start {
                text.push(' ');
            }
            let remaining = line_end - text.len() - 1;
            text.push_str(&word[..word.len().min(remaining)]);
        }
        text.push('\n');
    }
    Ok(text)
}

/// Opens a configurable large plain-text document, then verifies a plain
/// request is answered within the startup deadline.
/// Returns whether initialize succeeded, so the scenario can end gracefully.
async fn large_document_scenario(ctx: &mut Ctx<'_>) -> bool {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        ctx.report("R3", Verdict::Error, format!("initialize didn't succeed: {why}"));
        return false;
    }
    let mib = ctx.cfg.large_document_mib;
    let text = match large_document(mib) {
        Ok(text) => text,
        Err(why) => {
            ctx.report("R3", Verdict::Error, why);
            return true;
        }
    };
    let path = ctx.root.join(LARGE_FILE);
    if let Err(error) = std::fs::write(&path, text.as_bytes()) {
        ctx.report("R3", Verdict::Error, format!("couldn't write the large document: {error}"));
        return true;
    }
    ctx.record_workspace();
    let uri = file_uri(&path);
    if let Err(error) = ctx
        .s
        .notify(
            "textDocument/didOpen",
            Some(json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "plaintext",
                    "version": 1,
                    "text": text
                }
            })),
        )
        .await
    {
        ctx.report("R3", Verdict::Error, format!("couldn't send a complete didOpen: {error}"));
        return true;
    }

    let since = ctx.s.elapsed();
    let started = Instant::now();
    let timeout = ctx.cfg.startup_timeout;
    let reply = ctx.s.call(PROBE, Some(json!({})), timeout).await;
    let waited = ctx.s.elapsed();
    match reply {
        Ok(_) => ctx.pass_with(
            "R3",
            format!(
                "answered a plain request after {:.3} s following didOpen of a {mib} MiB document",
                started.elapsed().as_secs_f64()
            ),
        ),
        Err(error) => {
            let detail = format!(
                "didn't answer a plain request within {} s after didOpen of a {mib} MiB document ({})",
                timeout.as_secs(),
                describe_call_error(&error, timeout)
            );
            if let Some(status) = ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await {
                let detail = format!(
                    "the server exited with {} after didOpen of the {mib} MiB document; {detail}",
                    session::describe_status(status)
                );
                // A delivered plain request's answer may be in output lspcheck
                // couldn't read while it waited, so keep that window.
                match error {
                    CallError::Wait(_) => ctx.fail_absent_between("R3", since, waited, detail),
                    CallError::Write(_) => ctx.fail("R3", detail),
                }
            } else {
                // Only what lspcheck missed while it waited could have held
                // the answer, not what came during the wait for an exit.
                match error {
                    CallError::Wait(_) => ctx.fail_absent_between("R3", since, waited, detail),
                    CallError::Write(_) => ctx.report("R3", Verdict::Error, detail),
                }
            }
        }
    }
    true
}

/// K1's own document: identifier-like words on several lines, so the
/// generic positions fall on three different lines.
const K1_TEXT: &str = "alpha\n    beta = 1\ngamma(beta)\nlast line\n";

/// Initialize params for the capabilities scenario: the documents scenario's,
/// plus client capabilities for every request K1 may send, so a server that
/// advertises only what its client supports advertises them.
fn capabilities_initialize_params(root: &Path) -> Value {
    let mut params = documents_initialize_params(root);
    let doc = &mut params["capabilities"]["textDocument"];
    for (name, caps) in [
        ("declaration", json!({"linkSupport": false})),
        ("typeDefinition", json!({"linkSupport": false})),
        ("implementation", json!({"linkSupport": false})),
        ("signatureHelp", json!({})),
        ("rename", json!({"prepareSupport": true})),
        ("linkedEditingRange", json!({})),
        ("callHierarchy", json!({})),
        ("typeHierarchy", json!({})),
        ("moniker", json!({})),
        ("colorProvider", json!({})),
        ("rangeFormatting", json!({})),
        ("codeAction", json!({})),
        (
            "semanticTokens",
            json!({
                "requests": {"range": true, "full": true},
                "tokenTypes": [
                    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter", "parameter",
                    "variable", "property", "enumMember", "event", "function", "method", "macro", "keyword",
                    "modifier", "comment", "string", "number", "regexp", "operator", "decorator"
                ],
                "tokenModifiers": [
                    "declaration", "definition", "readonly", "static", "deprecated", "abstract", "async",
                    "modification", "documentation", "defaultLibrary"
                ],
                "formats": ["relative"]
            }),
        ),
    ] {
        doc[name] = caps;
    }
    params
}

/// A response's outcome, as K1 counts it.
fn k1_outcome(m: &Message) -> capabilities::Outcome {
    match &m.kind {
        Kind::Response { outcome: Outcome::Error { code: Some(code), .. }, .. } => capabilities::Outcome::Error(*code),
        _ => capabilities::Outcome::Answered,
    }
}

/// Adds the server's exit status to `why`, after waiting a bounded time for
/// it: a closed pipe can come before the exit is reported.
async fn with_exit(ctx: &mut Ctx<'_>, why: String) -> String {
    match ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await {
        Some(status) => format!("{why}; the server exited with {}", session::describe_status(status)),
        None => why,
    }
}

/// A request K1 sent, and the id whose response may still arrive during
/// shutdown or the final stdout drain.
struct K1Asked {
    method: &'static str,
    label: String,
    /// The request's id, unless lspcheck couldn't send it.
    id: Option<Id>,
    outcome: capabilities::Outcome,
}

/// Evidence held until session cleanup drains the final stdout, so replies
/// read after `leave` returns still count toward K1's verdict.
/// Each also holds what may excuse a MethodNotFound (see [`k1_excuse`]).
enum K1Pending {
    Judged(Judgement),
    Sent { asked: Vec<K1Asked>, notes: Vec<String>, withdrawable: Withdrawable },
    Mutation { asked: Vec<MutationAsked>, withdrawable: Withdrawable },
}

/// What may excuse a K1 MethodNotFound besides the server's registration
/// activity (see [`k1_excuse`]): when the scenario's initialize answer was
/// read, and the methods whose capability the client let the server register
/// dynamically.
#[derive(Debug, Clone, Default)]
struct Withdrawable {
    since: Duration,
    dynamic: HashSet<&'static str>,
}

/// K1: opens the profile's document (or lspcheck's own) and sends advertised
/// requests. Ends with a graceful shutdown when initialize succeeded;
/// judging waits for the final stdout drain (see [`K1Pending`]).
async fn capabilities_scenario(ctx: &mut Ctx<'_>) {
    let params = capabilities_initialize_params(&ctx.root);
    let reply = match ctx.initialize_with(params).await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            return ctx.report("K1", Verdict::Error, format!("initialize didn't succeed: {why}"));
        }
    };
    ctx.k1_pending = Some(k1(ctx, &reply).await);
    leave(ctx).await;
}

/// K1's verdict in one scenario, and what its requests showed by method. For
/// the mutation scenario, which K1 only samples, that is the failures alone.
fn judge_k1(pending: K1Pending, finish: &Finish) -> Option<(Judgement, Evidence)> {
    match pending {
        K1Pending::Judged(judgement) => Some((judgement, Evidence::default())),
        K1Pending::Sent { mut asked, notes, withdrawable } => {
            for a in &mut asked {
                let Some(id) = &a.id else { continue };
                if a.outcome == capabilities::Outcome::Unanswered
                    && let Some(m) = finish.answer_to(id)
                {
                    a.outcome = k1_outcome(m);
                }
                // MethodNotFound for the request is seen evidence even when
                // it isn't the first response with its id (J2 judges the
                // duplicate); only responses read after the request was sent
                // count. The first decides whether it is excused.
                if let Some(&(sent, _)) = finish.sent.iter().find(|(_, s)| s == id)
                    && let Some(i) = first_not_found(&finish.messages, id, sent)
                {
                    a.outcome = match k1_excuse(a.method, i, &withdrawable, finish) {
                        Some(excuse) => capabilities::Outcome::Excused(excuse),
                        None => capabilities::Outcome::Error(codes::METHOD_NOT_FOUND),
                    };
                }
            }
            // Output lspcheck missed after the first request was sent may
            // have held a MethodNotFound for any of them.
            let first_sent = finish
                .sent
                .iter()
                .filter(|(_, id)| asked.iter().any(|a| a.id.as_ref() == Some(id)))
                .map(|(at, _)| *at)
                .min();
            let evidence = Evidence::new(asked.iter().map(|a| (a.method, &a.outcome)));
            let asked: Vec<(String, capabilities::Outcome)> = asked.into_iter().map(|a| (a.label, a.outcome)).collect();
            let judgement = match capabilities::judge(&asked, &notes) {
                Judgement::Pass(detail) => {
                    match first_sent.and_then(|from| finish.missed_output_within(from, Duration::MAX)) {
                        Some(why) => Judgement::Error(format!(
                            "inconclusive, because {why}: a MethodNotFound for one of K1's requests may have been in \
                             output lspcheck didn't see ({detail})"
                        )),
                        None => Judgement::Pass(detail),
                    }
                }
                judgement => judgement,
            };
            Some((judgement, evidence))
        }
        K1Pending::Mutation { asked, withdrawable } => {
            // Only requests lspcheck wrote whole are K1's: a write that
            // failed part way asked the server nothing it must answer.
            let sent: HashSet<&Id> = finish.sent.iter().map(|(_, id)| id).collect();
            let asked: Vec<_> = asked.into_iter().filter(|a| sent.contains(&a.id)).collect();
            let (not_found, excused) = k1_not_found(&asked, &withdrawable, finish);
            // Each method excused, once, and how many requests it took.
            let withdrawn = (!excused.is_empty()).then(|| {
                let each: Vec<(&str, &capabilities::Excuse)> =
                    excused.iter().map(|(a, excuse)| (a.method, excuse)).collect();
                format!("{} ({} request(s))", capabilities::excused_notes(&each).join("; "), excused.len())
            });
            if not_found.is_empty() {
                // As in the capabilities scenario, output missed after the
                // first request was sent may have held a MethodNotFound, for
                // a request whose MethodNotFound wasn't already excused.
                let first_sent = asked.iter().map(|a| a.at).min()?;
                let open = excused.len() < asked.len();
                let missed = open.then(|| finish.missed_output_within(first_sent, Duration::MAX)).flatten().map(|why| {
                    let mut detail = format!(
                        "inconclusive, because {why}: a MethodNotFound for one of the {} advertised request(s) about \
                         the mutated documents may have been in output lspcheck didn't see",
                        asked.len()
                    );
                    if let Some(note) = &withdrawn {
                        detail = format!("{detail}; {note}");
                    }
                    Judgement::Error(detail)
                });
                // An excused MethodNotFound judges nothing, but name it.
                return missed.or(withdrawn.map(Judgement::NotExercised)).map(|j| (j, Evidence::default()));
            }
            let n = not_found.len();
            let more = n.saturating_sub(K1_NAMED);
            let tail = if more > 0 { format!("; and {more} more") } else { String::new() };
            let named: Vec<_> = not_found.iter().take(K1_NAMED).map(|a| a.label.as_str()).collect();
            let mut detail = format!(
                "MethodNotFound (-32601) for {n} advertised request(s) about the mutated documents: {}{tail}",
                named.join(", ")
            );
            if let Some(note) = withdrawn {
                detail = format!("{detail}; {note}");
            }
            // Every method, not only those the detail names.
            let not_found = not_found.iter().map(|a| a.method).collect();
            Some((Judgement::Fail(detail), Evidence { not_found, ..Evidence::default() }))
        }
    }
}

/// A mutation K1 request.
#[derive(Debug, Clone)]
struct MutationAsked {
    id: Id,
    /// When it was sent.
    at: Duration,
    method: &'static str,
    /// The method, then " in " and where.
    label: String,
    case: Option<u64>,
}

/// The mutation scenario's requests answered with MethodNotFound, read at
/// any time after each was sent; then those whose first such answer is
/// excused (see [`k1_excuse`]), each with why.
fn k1_not_found<'a>(
    asked: &'a [MutationAsked],
    withdrawable: &Withdrawable,
    finish: &Finish,
) -> (Vec<&'a MutationAsked>, Vec<(&'a MutationAsked, capabilities::Excuse)>) {
    let by_id: HashMap<_, _> = asked.iter().enumerate().map(|(i, a)| (&a.id, i)).collect();
    let mut first: Vec<Option<usize>> = vec![None; asked.len()];
    for (n, (at, m)) in finish.messages.iter().enumerate() {
        if let Some(&i) = m.response_id().and_then(|id| by_id.get(id))
            && *at >= asked[i].at
            && first[i].is_none()
            && k1_outcome(m) == capabilities::Outcome::Error(codes::METHOD_NOT_FOUND)
        {
            first[i] = Some(n);
        }
    }
    let (mut not_found, mut excused) = (Vec::new(), Vec::new());
    for (a, first) in asked.iter().zip(first) {
        let Some(n) = first else { continue };
        match k1_excuse(a.method, n, withdrawable, finish) {
            Some(excuse) => excused.push((a, excuse)),
            None => not_found.push(a),
        }
    }
    (not_found, excused)
}

/// The index in `messages` of the first MethodNotFound answering `id` read
/// at or after `sent`.
fn first_not_found(messages: &[(Duration, Message)], id: &Id, sent: Duration) -> Option<usize> {
    messages.iter().position(|(at, m)| {
        *at >= sent
            && m.response_id() == Some(id)
            && k1_outcome(m) == capabilities::Outcome::Error(codes::METHOD_NOT_FOUND)
    })
}

/// Why the MethodNotFound for `method` at index `at` in the session's
/// messages isn't judged, if it isn't: the server may have withdrawn the
/// method by then. lspcheck doesn't track which registrations are in force,
/// since ids, document selectors and replacements can't be followed soundly,
/// so it is excused when lspcheck had read any registration or unregistration
/// for the method's registration method, or when the client let the server
/// register the method dynamically and lspcheck missed output between the
/// initialize answer and the MethodNotFound. A registration counts once
/// read, whether or not lspcheck's acknowledgement got through.
fn k1_excuse(method: &str, at: usize, withdrawable: &Withdrawable, finish: &Finish) -> Option<capabilities::Excuse> {
    let registered = capabilities::registration_method(method);
    if finish.messages[..at].iter().any(|(_, m)| registers(m, registered)) {
        return Some(capabilities::Excuse::Registration);
    }
    if !withdrawable.dynamic.contains(method) {
        return None;
    }
    finish.missed_output_within(withdrawable.since, finish.messages[at].0).map(capabilities::Excuse::Missed)
}

/// Whether `m` is a `client/registerCapability` or
/// `client/unregisterCapability` request with an entry for `method`, whatever
/// its id or options.
fn registers(m: &Message, method: &str) -> bool {
    // The spec keeps the misspelt `unregisterations` for compatibility.
    let list = match &m.kind {
        Kind::Request { method, .. } if method == "client/registerCapability" => "/params/registrations",
        Kind::Request { method, .. } if method == "client/unregisterCapability" => "/params/unregisterations",
        _ => return false,
    };
    m.value.pointer(list).and_then(Value::as_array).is_some_and(|each| each.iter().any(|e| e["method"] == method))
}

/// K1's requests, after a successful initialize. The caller leaves.
async fn k1(ctx: &mut Ctx<'_>, reply: &Message) -> K1Pending {
    let Some(caps) = initialize_capabilities(reply).filter(|c| c.is_object()).cloned() else {
        return K1Pending::Judged(Judgement::NotExercised("initialize had no capabilities object (see L2)".into()));
    };
    let encoding = match negotiated_encoding(reply, &ctx.offered) {
        Ok(encoding) => encoding,
        Err(why) => return K1Pending::Judged(Judgement::Error(why)),
    };
    let (name, language_id, given) = match &ctx.cfg.document {
        Some(d) => (d.path.clone(), d.language_id.clone(), d.positions.clone()),
        None => (K1_FILE.to_string(), "plaintext".to_string(), None),
    };
    let path: PathBuf =
        std::iter::once(ctx.root.as_os_str()).chain(name.split('/').map(std::ffi::OsStr::new)).collect();
    if ctx.cfg.document.is_none() {
        if let Err(e) = std::fs::write(&path, K1_TEXT) {
            return K1Pending::Judged(Judgement::Error(format!("couldn't write {name}: {e}")));
        }
        ctx.record_workspace();
    }
    // The text as the server finds it on disk. A profile's was checked when
    // the profile was read, but the fixture may have changed since.
    let text = match std::fs::read(&path).map(String::from_utf8) {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => {
            return K1Pending::Judged(Judgement::Error(format!("{name} in the workspace isn't UTF-8 text")));
        }
        Err(e) => {
            return K1Pending::Judged(Judgement::Error(format!("couldn't read {name} in the workspace: {e}")));
        }
    };
    let spots = match given {
        Some(spots) => {
            if let Some(e) = spots.iter().find_map(|s| s.check(&text).err()) {
                return K1Pending::Judged(Judgement::Error(format!("{name} changed since the profile was read: {e}")));
            }
            spots
        }
        None => capabilities::identifier_spots(&text, capabilities::GENERIC_POSITIONS),
    };
    // A document without identifier-like tokens is asked about at its start.
    let spots = if spots.is_empty() { vec![Spot { line: 0, column: 0 }] } else { spots };
    let uri = file_uri(&path);
    let opened = opens_documents(reply);
    let doc = capabilities::Document { uri: &uri, language_id: &language_id, text: &text, opened };
    let (requests, mut notes) = capabilities::requests(&caps, &doc, &spots, encoding);
    if requests.iter().any(|r| r.params.get("textDocument").is_some()) {
        let doc = json!({"uri": uri, "languageId": language_id, "version": 1, "text": text});
        if let Err(e) = ctx.s.notify("textDocument/didOpen", Some(json!({"textDocument": doc}))).await {
            return K1Pending::Judged(Judgement::Error(format!("lspcheck couldn't send didOpen for {name}: {e}")));
        }
    }

    let mut asked: Vec<K1Asked> = Vec::new();
    let mut wait = true;
    for (i, r) in requests.iter().enumerate() {
        let sent = match if wait {
            ask(ctx, r.method, r.params.clone()).await.map(|(a, reply)| (a.id, reply.ok()))
        } else {
            ctx.s.request(r.method, Some(r.params.clone())).await.map(|id| (id, None))
        } {
            Ok((id, Some(m))) => {
                K1Asked { method: r.method, label: r.label.clone(), id: Some(id), outcome: k1_outcome(&m) }
            }
            Ok((id, None)) => {
                wait = false;
                K1Asked {
                    method: r.method,
                    label: r.label.clone(),
                    id: Some(id),
                    outcome: capabilities::Outcome::Unanswered,
                }
            }
            Err(e) => {
                let why = if e == WriteError::Closed { with_exit(ctx, e.to_string()).await } else { e.to_string() };
                K1Asked {
                    method: r.method,
                    label: r.label.clone(),
                    id: None,
                    outcome: capabilities::Outcome::Undelivered(why),
                }
            }
        };
        let stop = matches!(sent.outcome, capabilities::Outcome::Undelivered(_));
        asked.push(sent);
        if stop {
            // The cause is in the failed request's entry; name the rest once.
            let rest: Vec<&str> = requests[i + 1..].iter().map(|remaining| remaining.label.as_str()).collect();
            if !rest.is_empty() {
                notes.insert(0, format!("not sent after that: {}", rest.join(", ")));
            }
            break;
        }
    }
    K1Pending::Sent { asked, notes, withdrawable: ctx.withdrawable.clone() }
}

/// The index in `messages` of the first answer to `id` (see [`is_answer`])
/// read at or after `since`, looking from index `from` on.
fn answer_index(messages: &[(Duration, Message)], id: &Id, since: Duration, from: usize) -> Option<usize> {
    (from..messages.len()).find(|&i| {
        let (at, m) = &messages[i];
        *at >= since && is_answer(m) && m.response_id() == Some(id)
    })
}

/// Waits until `deadline` for an answer to the request `id`, returning its
/// index in the session's messages. Only what was read once the session
/// registered the request can answer it, as for the session's own matching.
/// That matching ends at any message with the id, so one without a
/// well-formed outcome doesn't stall every later wait (J5 judges it); a check
/// that asks for an answer keeps waiting past it.
async fn wait_answer(s: &mut Session, id: &Id, deadline: Instant) -> Result<usize, WaitError> {
    let since = s.registered_at(id).expect("lspcheck registered the request it waits for");
    let mut next = 0;
    loop {
        if let Some(i) = answer_index(&s.messages, id, since, next) {
            return Ok(i);
        }
        next = s.messages.len();
        match s.recv(deadline).await {
            Recv::Message(_) | Recv::Problem(_) => {}
            Recv::Closed => return Err(WaitError::Closed),
            Recv::Timeout => return Err(WaitError::Timeout),
        }
    }
}

/// Sends a request with `id` and waits for an answer to it, all by one
/// deadline, past any message with the id that isn't one. Returns the
/// answer's index in the session's messages.
async fn call_for_answer(s: &mut Session, id: &Id, timeout: Duration) -> Result<usize, CallError> {
    let deadline = Instant::now() + timeout;
    s.call_with_id_until(id, PROBE, Some(json!({})), deadline).await?;
    wait_answer(s, id, deadline).await.map_err(CallError::Wait)
}

/// When a response with the request `id`'s id but no well-formed outcome was
/// first read after the session registered the request, and what is wrong
/// with it. It carries the id but answers nothing (J5 judges it), so a check
/// that waited for an answer says it came.
fn outcomeless(s: &Session, id: &Id) -> Option<(Duration, String)> {
    let since = s.registered_at(id)?;
    s.messages.iter().find_map(|(at, m)| {
        let why = answer_problem(m).filter(|_| *at >= since && m.response_id() == Some(id))?;
        Some((*at, why))
    })
}

fn describe_outcomeless((at, why): &(Duration, String)) -> String {
    format!("at {} ms a message with its id came, but it was {why} (see J5)", at.as_millis())
}

/// Whether a response is the MethodNotFound a server sends for a
/// notification it doesn't handle, naming `$/cancelRequest`: an error with
/// code -32601 whose message names the method as a whole token. A longer
/// name that begins with it, such as `$/cancelRequestMetrics`, names
/// something else; the text anywhere else (in the error's data, say), or in
/// another error, such as `initialized` failing, says nothing about what it
/// answers.
fn cancel_not_found(m: &Message) -> bool {
    const NAME: &str = "$/cancelRequest";
    if m.value.pointer("/error/code").and_then(Value::as_number).and_then(message::integer_value)
        != Some(codes::METHOD_NOT_FOUND)
    {
        return false;
    }
    let part_of_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '/' | '$' | '-');
    let Some(text) = m.value.pointer("/error/message").and_then(Value::as_str) else { return false };
    text.match_indices(NAME).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(part_of_name)
            && !text[i + NAME.len()..].chars().next().is_some_and(part_of_name)
    })
}

/// C3's evidence: the id-less responses among `messages[from..]` read from
/// `cancel_at`, when lspcheck began writing the first cancel, until `end`,
/// with whether each is known to answer a cancel (see [`cancel_not_found`]).
/// Until `exit` the only notifications lspcheck sends are `initialized` and
/// the cancels, and JSON-RPC gives a response without an id nothing that says
/// which one it answers. Any of them answers some notification, which J3
/// judges.
fn c3_replies(
    messages: &[(Duration, Message)],
    from: usize,
    cancel_at: Duration,
    end: Duration,
) -> Vec<(String, bool)> {
    messages[from..]
        .iter()
        .filter(|(at, _)| *at >= cancel_at && *at < end)
        .filter_map(|(at, m)| idless_reply(at, m).map(|what| (what, cancel_not_found(m))))
        .collect()
}

fn describe_response(m: &Message) -> String {
    match &m.kind {
        Kind::Response { outcome, .. } => describe_outcome(outcome),
        _ => unreachable!("wait_response returns a response"),
    }
}

/// How a cancelled request was answered, for C1's detail.
fn describe_cancelled_answer(m: &Message) -> String {
    match &m.kind {
        Kind::Response { outcome: Outcome::Result(_), .. } => "answered with a result".into(),
        Kind::Response { outcome: Outcome::Error { code: Some(codes::REQUEST_CANCELLED), .. }, .. } => {
            "answered with RequestCancelled (-32800)".into()
        }
        _ => format!("answered with {}", describe_response(m)),
    }
}

/// Cancellation: one response to a cancelled request, none to a cancel of an
/// unknown or finished one, and no response to `$/cancelRequest` itself.
///
/// What a server says about a cancel can come at any time, so the verdicts
/// are given at the end, over everything read before lspcheck sent `exit`.
/// An inspection limit or an unreadable frame before then turns what would be
/// a pass into an error, because the frame lspcheck missed may have been the
/// reply these checks look for.
async fn cancellation(ctx: &mut Ctx<'_>) {
    const CHECKS: [&str; 3] = ["C1", "C2", "C3"];
    let reply = match ctx.initialize().await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            for id in CHECKS {
                ctx.report(id, Verdict::Error, format!("initialize didn't succeed: {why}"));
            }
            return;
        }
    };
    let t = ctx.cfg.request_timeout;

    // A plain request first, so that a reply to `initialized` is most likely
    // read before the cancels (C3 only counts replies read after the first
    // cancel was written).
    if ctx.s.call(PROBE, Some(json!({})), t).await.is_err() {
        for id in CHECKS {
            ctx.report(id, Verdict::Error, "not judged: the plain request sent after `initialized` went unanswered");
        }
        leave(ctx).await;
        return;
    };

    // C1. The request and its cancellation go out before anything is read, so
    // the server has both when it decides the request's fate. `workspace/symbol`
    // is used when it is advertised, because the stand-in can hold that one.
    let (method, params, which) = if advertises_symbol(&reply) {
        ("workspace/symbol", json!({"query": ""}), "workspace/symbol (the server advertises workspaceSymbolProvider)")
    } else {
        (PROBE, json!({}), "lspcheck/probe (the server doesn't advertise workspaceSymbolProvider)")
    };
    let r = ctx.s.fresh_id();
    let request = serde_json::to_vec(&message::request(&r, method, Some(params))).expect("JSON values serialize");
    let mut bytes = transport::encode(&request);
    let split = bytes.len();
    bytes.extend(frame(&message::notification("$/cancelRequest", Some(json!({"id": r.to_value()})))));
    let deadline = Instant::now() + t;
    let sent = match ctx.s.begin_request(&r, method, deadline).await {
        Err(e) => Err(format!("couldn't prepare the request: {e}")),
        Ok(()) => {
            // Anything read before the request was written can't answer it.
            let from = (ctx.s.messages.len(), ctx.s.elapsed());
            match ctx.s.write_pieces(&bytes, &[split], Duration::ZERO, deadline).await {
                // Nothing read before the cancel's write began can answer it.
                Ok(pieces) => Ok((from, *pieces.last().expect("a whole write has a last piece"))),
                Err(e) => {
                    ctx.s.abort_request(&r);
                    Err(format!("couldn't send the request and its cancellation: {e}"))
                }
            }
        }
    };
    let ((after_send, written_at), cancel_at) = match sent {
        Ok(from) => from,
        Err(why) => {
            ctx.report("C1", Verdict::Error, format!("{which}: lspcheck {why}"));
            for id in ["C2", "C3"] {
                ctx.report(id, Verdict::Error, "not judged: the C1 request couldn't be sent");
            }
            leave(ctx).await;
            return;
        }
    };
    // A message with R's id but no outcome isn't the response C1 asks for,
    // so the wait goes on past it until R's deadline.
    let answer = wait_answer(&mut ctx.s, &r, deadline).await;

    // Whether the server still answers, without which nothing it didn't
    // send can be judged. Once answered (see `is_answer`), this plain request
    // is also the finished request C2 cancels. One that got only a message
    // with its id but no outcome by its deadline may not have finished (the
    // server may still be working on it), so C2 doesn't cancel it.
    let mut stopped: Option<String> = None;
    let mut c1_probe: Option<CallError> = None;
    let mut finished: Option<Id> = None;
    let mut control_unfinished: Option<String> = None;
    let control = ctx.s.fresh_id();
    match call_for_answer(&mut ctx.s, &control, t).await {
        Ok(_) => finished = Some(control),
        Err(CallError::Wait(WaitError::Timeout)) if let Some((_, why)) = outcomeless(&ctx.s, &control) => {
            control_unfinished = Some(why);
        }
        Err(e) => {
            stopped = Some("the server stopped answering (see C1)".into());
            c1_probe = Some(e);
        }
    }

    // C2. An id never sent, then the finished plain request if there is
    // one. R is never cancelled again, so any later response to R is C1's
    // evidence and can't be taken for a reply to C2's cancels. Each cancel is
    // followed by its own plain request, so no read holds three of lspcheck's
    // frames: a server that mishandles coalesced frames (F4) can't fail this
    // check for that.
    let unknown = ctx.s.fresh_id();
    let c2_from = ctx.s.messages.len();
    // When the cancel for the finished request was sent: only a response to
    // it read after then can answer that cancel.
    let mut finished_cancelled_at: Option<Duration> = None;
    // A plain request in C2 that went unanswered (see `is_answer`): the
    // error, its id, and when it was sent.
    let mut c2_problem: Option<(CallError, Id, Duration)> = None;
    let mut c2_unsent: Option<WriteError> = None;
    // When C2's first cancel was sent: only what came after can be about it.
    let mut c2_started: Option<Duration> = None;
    if c1_probe.is_none() {
        for cancelled in std::iter::once(&unknown).chain(finished.as_ref()) {
            let at = ctx.s.elapsed();
            c2_started.get_or_insert(at);
            let note = message::notification("$/cancelRequest", Some(json!({"id": cancelled.to_value()})));
            if let Err(e) = ctx.s.send(&note).await {
                c2_unsent = Some(e);
                break;
            }
            if cancelled != &unknown {
                finished_cancelled_at = Some(at);
            }
            let asked = ctx.s.elapsed();
            let live = ctx.s.fresh_id();
            if let Err(e) = call_for_answer(&mut ctx.s, &live, t).await {
                c2_problem = Some((e, live, asked));
                stopped = Some("the server stopped answering (see C2)".into());
                break;
            }
        }
    }

    let end = leave(ctx).await;
    // What lspcheck missed counts against a check only when it was missed
    // where that check's evidence would be: from R for C1 and C3, and from
    // C2's first cancel for C2.
    let incomplete_c1 = ctx.s.incomplete_within(written_at, end);
    let incomplete_c2 = c2_started.and_then(|from| ctx.s.incomplete_within(from, end));
    let incomplete_c3 = ctx.s.incomplete_within(written_at, end);
    let inconclusive = |why: &str, what: &str| format!("inconclusive, because {why}: it may have held {what}");
    // Indices of the messages read before `end`, from `from` on.
    let msgs = &ctx.s.messages;
    let window = |from: usize| (from..msgs.len()).filter(|&i| msgs[i].0 < end);

    // C1. A missing reply is judged again when the session ends, in case a
    // frame then unfinished turns out to have swallowed it.
    let mut c1_absent = None;
    // A pass that assumed nothing was missed: rechecked at the end.
    let mut c1_again = None;
    // An answer read after lspcheck stopped waiting but before `exit` still
    // answers R: `--timeout` is lspcheck's limit, not the protocol's.
    // Only one read once the session registered the request can answer it.
    let late_answer = |id: &Id| {
        let since = ctx.s.registered_at(id)?;
        window(0).find(|&i| msgs[i].0 >= since && is_answer(&msgs[i].1) && msgs[i].1.response_id() == Some(id))
    };
    let answer = answer.or_else(|wait| late_answer(&r).ok_or(wait));
    let live_answered_late = c2_problem.as_ref().is_some_and(|(_, live, _)| late_answer(live).is_some());
    // The server didn't stop: it answered C2's request late, so C3 isn't
    // left waiting on a reply that could still come.
    if live_answered_late {
        stopped = None;
    }
    let c1 = match answer {
        Err(wait) => {
            let e = CallError::Wait(wait);
            let mut why = format!("{which}: no response after $/cancelRequest ({})", describe_call_error(&e, t));
            if let Some(came) = outcomeless(&ctx.s, &r) {
                why.push_str(&format!("; {}", describe_outcomeless(&came)));
            }
            // An answer read any time before `exit` would have counted, so
            // only a frame missed before then could have been it.
            match ctx.s.incomplete_within(written_at, end) {
                Some(missed) => (Verdict::Error, format!("inconclusive, because {missed}: {why}")),
                None => {
                    c1_absent = Some((written_at, end));
                    (Verdict::Fail, why)
                }
            }
        }
        Ok(first) => {
            let how = describe_cancelled_answer(&msgs[first].1);
            // A second answer read any time before `exit`: lspcheck never
            // names R again, so no later message of its can have caused it.
            let again = window(first + 1).find(|&i| is_answer(&msgs[i].1) && msgs[i].1.response_id() == Some(&r));
            if let Some(i) = again {
                let then = describe_response(&msgs[i].1);
                (Verdict::Fail, format!("{which} was answered twice: {how}, then {then}"))
            } else if let Some(e) = &c1_probe {
                let why = format!(
                    "inconclusive: {which}: {how}, but the plain request that followed {}, so a second reply could still come",
                    describe_call_error(e, t)
                );
                (Verdict::Error, why)
            } else if let Some(why) = &incomplete_c1 {
                (Verdict::Error, inconclusive(why, &format!("a second response to {which}")))
            } else {
                c1_again = Some(inconclusive(MISSED, &format!("a second response to {which}")));
                (Verdict::Pass, format!("{which}: {how}, and only once"))
            }
        }
    };
    // C2: a response carrying the id never sent. One carrying the finished
    // request's id, read after its cancel, may be a late duplicate of its
    // answer (J2's finding) rather than a reply to the cancel, whatever it
    // holds (RequestCancelled too: a server may answer a request it is still
    // tidying up after with one), so it leaves C2 inconclusive.
    let offending = window(c2_from).find_map(|i| {
        let id = msgs[i].1.response_id()?;
        (*id == unknown).then(|| (id.clone(), describe_response(&msgs[i].1)))
    });
    let ambiguous = finished.as_ref().zip(finished_cancelled_at).and_then(|(done, cancelled_at)| {
        let i = window(c2_from).find(|&i| msgs[i].0 >= cancelled_at && msgs[i].1.response_id() == Some(done))?;
        Some((done.clone(), describe_response(&msgs[i].1)))
    });
    // C3. Only an id-less MethodNotFound naming `$/cancelRequest`, read once
    // the first cancel's write began, is known to answer a cancel.
    let after = c3_replies(msgs, after_send, cancel_at, end);
    match c1_absent {
        Some((since, waited)) => ctx.fail_absent_between("C1", since, waited, c1.1),
        None => ctx.report("C1", c1.0, c1.1),
    }
    if let Some(detail) = c1_again {
        ctx.unless_missed(written_at, end, Verdict::Error, detail);
    }

    if let Some((id, what)) = offending {
        ctx.fail(
            "C2",
            format!("after a $/cancelRequest for an id never sent ({id}), the server sent {what} with that id"),
        );
    } else if c1_probe.is_some() {
        ctx.report("C2", Verdict::Error, "not judged: the server stopped answering (see C1)");
    } else if let Some(e) = c2_unsent {
        ctx.report("C2", Verdict::Error, format!("lspcheck couldn't send a $/cancelRequest: {e}"));
    } else if let Some((e, live, asked)) = c2_problem {
        let mut why = format!(
            "the server stopped answering after cancelling an unknown or finished request ({})",
            describe_call_error(&e, t)
        );
        if let Some(came) = outcomeless(&ctx.s, &live) {
            why.push_str(&format!("; {}", describe_outcomeless(&came)));
        }
        // An answer read before `exit` would have made C2 inconclusive, so a
        // frame missed any time before then could have been it.
        match (e, ctx.s.incomplete_within(asked, end)) {
            (CallError::Write(_), _) => ctx.report("C2", Verdict::Error, why),
            (CallError::Wait(_), Some(missed)) => {
                ctx.report("C2", Verdict::Error, format!("inconclusive, because {missed}: {why}"))
            }
            (CallError::Wait(_), None) if live_answered_late => ctx.report(
                "C2",
                Verdict::Error,
                format!(
                    "inconclusive: the request was answered only after lspcheck stopped waiting, before exit: {why}"
                ),
            ),
            (CallError::Wait(_), None) => ctx.fail_absent_between("C2", asked, end, why),
        }
    } else if let Some((id, what)) = ambiguous {
        let why = format!(
            "inconclusive: after a $/cancelRequest for a finished request ({id}), the server sent {what} with that id; \
             it may be a late second answer to the request (see J2) rather than a reply to the cancel"
        );
        ctx.report("C2", Verdict::Error, why);
    } else if let Some(why) = control_unfinished {
        let unknown_case = match &incomplete_c2 {
            Some(missed) => format!("a reply to cancelling an id never sent may have gone unseen, because {missed}"),
            None => "cancelling an id never sent drew no reply".into(),
        };
        ctx.report(
            "C2",
            Verdict::Error,
            format!(
                "not exercised for a finished request: the plain request lspcheck would have cancelled got only a \
                 message with its id, which was {why} (see J5), so it may not have finished; {unknown_case}"
            ),
        );
    } else if let Some(why) = &incomplete_c2 {
        ctx.report("C2", Verdict::Error, inconclusive(why, "a reply to one of the cancels"));
    } else {
        ctx.pass_with(
            "C2",
            "cancelling an id never sent and a finished request drew no reply, and the server kept serving",
        );
        if let Some(from) = c2_started {
            ctx.unless_missed(from, end, Verdict::Error, inconclusive(MISSED, "a reply to one of the cancels"));
        }
    }

    // C3.
    if let Some((what, _)) = after.iter().find(|(_, named)| *named) {
        ctx.fail("C3", format!("{what}, answering a $/cancelRequest notification"));
    } else if let Some((what, _)) = after.first() {
        let more = if after.len() > 1 { format!(" (and {} more)", after.len() - 1) } else { String::new() };
        ctx.report(
            "C3",
            Verdict::Error,
            format!(
                "{what}{more} after the first cancel; nothing in it says whether it answers `initialized` or a cancel \
                 (either way it answers a notification, see J3)"
            ),
        );
    } else if let Some(why) = &stopped {
        ctx.report("C3", Verdict::Error, format!("not judged: {why}, so a reply could still come"));
    } else if let Some(why) = &incomplete_c3 {
        ctx.report("C3", Verdict::Error, inconclusive(why, "a reply to a $/cancelRequest"));
    } else {
        ctx.pass_with("C3", "no response answered a $/cancelRequest notification");
        ctx.unless_missed(written_at, end, Verdict::Error, inconclusive(MISSED, "a reply to a $/cancelRequest"));
    }
}

/// How a response without an id (no `id` member, or `id: null`) looks, if
/// `m` is one. A malformed message that carries an id is J5's business.
fn idless_reply(at: &Duration, m: &Message) -> Option<String> {
    match &m.kind {
        Kind::Response { id: Id::Null, outcome } => {
            Some(format!("at {} ms, the server sent {} with id null", at.as_millis(), describe_outcome(outcome)))
        }
        Kind::Invalid(_)
            if (m.value.get("result").is_some() || m.value.get("error").is_some())
                && m.value.get("id").is_none_or(Value::is_null) =>
        {
            let text = session::preview(m.value.to_string().as_bytes());
            Some(format!("at {} ms, the server sent a response without an id: {text}", at.as_millis()))
        }
        _ => None,
    }
}

/// Shuts the server down as a client would and returns when lspcheck stopped
/// waiting for replies to what came before: when it sent `exit`, or gave up
/// on `shutdown`. Everything read by then has been taken in.
async fn leave(ctx: &mut Ctx<'_>) -> Duration {
    leave_timed(ctx).await.1
}

/// [`leave`], also returning when lspcheck began writing `shutdown`: after it
/// had taken in what was already read and answered what that asked, so
/// anything read before then can't be about shutdown. `None` if it never
/// began.
async fn leave_timed(ctx: &mut Ctx<'_>) -> (Option<Duration>, Duration) {
    let id = ctx.s.fresh_id();
    let shut = ctx.s.call_with_id(&id, "shutdown", None, ctx.cfg.request_timeout).await.is_ok();
    let began = ctx.s.registered_at(&id);
    let end = ctx.s.elapsed();
    if shut && ctx.s.notify("exit", None).await.is_ok() {
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
    ctx.s.take_in();
    (began, end)
}

/// The method whose notifications carry diagnostics.
const PUBLISH_DIAGNOSTICS: &str = "textDocument/publishDiagnostics";
/// How long lspcheck waits for diagnostics labelled with the version it sent.
/// Absence fails nothing, so the wait only buys evidence.
const DIAGNOSTICS_WAIT: Duration = Duration::from_secs(3);
/// The version document A is opened with. A distinctive base catches a server
/// that labels diagnostics with a counter of its own.
const DOC_A_VERSION: i64 = 41;

/// A request lspcheck sent about a document.
struct Asked {
    id: Id,
    method: &'static str,
    params: Value,
    /// When lspcheck began writing it.
    at: Duration,
}

/// Initialize params for the documents scenario: the usual ones, plus the
/// client capabilities for the requests it may send.
fn documents_initialize_params(root: &Path) -> Value {
    let mut params = initialize_params(root);
    let doc = &mut params["capabilities"]["textDocument"];
    for (name, caps) in [
        ("foldingRange", json!({"lineFoldingOnly": false})),
        ("selectionRange", json!({})),
        ("documentHighlight", json!({})),
        ("documentLink", json!({})),
        ("codeLens", json!({})),
        ("diagnostic", json!({"relatedDocumentSupport": false})),
        ("inlayHint", json!({})),
        ("formatting", json!({})),
    ] {
        doc[name] = caps;
    }
    params
}

/// The encoding positions are counted in: the server's `positionEncoding`, or
/// UTF-16 when it chose none. One not in the `offered` list, other than
/// UTF-16, is L2's failure, and leaves nothing D1 could count in.
fn negotiated_encoding(reply: &Message, offered: &[String]) -> Result<Encoding, String> {
    let Kind::Response { outcome: Outcome::Result(result), .. } = &reply.kind else { unreachable!() };
    match result.pointer("/capabilities/positionEncoding") {
        None => Ok(Encoding::Utf16),
        Some(Value::String(name)) if name == "utf-16" || offered.contains(name) => Encoding::from_name(name)
            .ok_or_else(|| format!("not judged: lspcheck can't count positions in positionEncoding {name:?}")),
        Some(other) => {
            Err(format!("not judged: the server chose positionEncoding {other}, which lspcheck didn't offer (see L2)"))
        }
    }
}

/// Whether a server capability is advertised: `true`, or an options object.
fn advertises(caps: &Value, name: &str) -> bool {
    matches!(caps.get(name), Some(Value::Bool(true) | Value::Object(_)))
}

/// The advertised requests about a document at `uri`, with their params.
/// Every position sent is counted in the negotiated encoding, of `text`.
fn document_requests(caps: &Value, uri: &str, text: &str, encoding: Encoding) -> Vec<(&'static str, Value)> {
    let pos = |p: Position| json!({"line": p.line, "character": p.character});
    let doc = json!({"uri": uri});
    let lines = text::split_lines(text);
    // `word` is on line 0 of document A and line 2 of document B; find it.
    let word_line = lines.iter().position(|l| l.contains("word")).expect("the document has a word");
    let (word, _) = documents::span_in(text, word_line, "word", encoding);
    // `word` is ASCII, so two units in is inside it in every encoding.
    let inside = Position { line: word_line, character: word.character + 2 };
    let l0_end = Position { line: word_line, character: text::line_length(lines[word_line], encoding) };
    // `name` is on line 2 of version 41, line 3 of version 42, and line 4 of B.
    let name_line = lines.iter().position(|l| l.contains("name")).expect("the document has a name");
    let (_, name_end) = documents::span_in(text, name_line, "name", encoding);
    // The empty line after the final newline ends the document.
    let whole = json!({"start": {"line": 0, "character": 0}, "end": {"line": lines.len() - 1, "character": 0}});
    [
        ("documentSymbolProvider", "textDocument/documentSymbol", json!({"textDocument": doc})),
        ("foldingRangeProvider", "textDocument/foldingRange", json!({"textDocument": doc})),
        ("documentLinkProvider", "textDocument/documentLink", json!({"textDocument": doc})),
        ("codeLensProvider", "textDocument/codeLens", json!({"textDocument": doc})),
        ("inlayHintProvider", "textDocument/inlayHint", json!({"textDocument": doc, "range": whole})),
        (
            "documentFormattingProvider",
            "textDocument/formatting",
            json!({"textDocument": doc, "options": {"tabSize": 4, "insertSpaces": true}}),
        ),
        ("diagnosticProvider", "textDocument/diagnostic", json!({"textDocument": doc})),
        ("hoverProvider", "textDocument/hover", json!({"textDocument": doc, "position": pos(word)})),
        (
            "documentHighlightProvider",
            "textDocument/documentHighlight",
            json!({"textDocument": doc, "position": pos(word)}),
        ),
        (
            "selectionRangeProvider",
            "textDocument/selectionRange",
            json!({"textDocument": doc, "positions": [pos(word), pos(inside), pos(l0_end), pos(name_end)]}),
        ),
    ]
    .into_iter()
    .filter(|(cap, ..)| advertises(caps, cap))
    .map(|(_, method, params)| (method, params))
    .collect()
}

/// Sends one request and waits for its response, all by one `--timeout`
/// deadline. Errs when lspcheck couldn't send it.
async fn ask(
    ctx: &mut Ctx<'_>,
    method: &'static str,
    params: Value,
) -> Result<(Asked, Result<Message, WaitError>), WriteError> {
    let deadline = Instant::now() + ctx.cfg.request_timeout;
    let id = ctx.s.fresh_id();
    let bytes = frame(&message::request(&id, method, Some(params.clone())));
    ctx.s.begin_request(&id, method, deadline).await?;
    let at = ctx.s.elapsed();
    if let Err(e) = ctx.s.write_split(&bytes, &[], Duration::ZERO, deadline).await {
        ctx.s.abort_request(&id);
        return Err(e);
    }
    let answer = ctx.s.wait_response(&id, deadline).await;
    Ok((Asked { id, method, params, at }, answer))
}

/// Whether a message is a `publishDiagnostics` for `uri` labelled `version`.
fn labelled_diagnostics(m: &Message, uri: &str, version: i64) -> bool {
    m.method() == Some(PUBLISH_DIAGNOSTICS)
        && m.value.pointer("/params/uri").and_then(Value::as_str).is_some_and(|u| documents::same_uri(u, uri))
        && m.value.pointer("/params/version").and_then(documents::version_number) == Some(version)
}

/// Reads until diagnostics for `uri` labelled `version` have been read (from
/// message `from` on), or for [`DIAGNOSTICS_WAIT`], answering the server's
/// requests meanwhile.
async fn await_diagnostics(ctx: &mut Ctx<'_>, uri: &str, version: i64, from: usize) {
    let deadline = Instant::now() + DIAGNOSTICS_WAIT;
    let mut checked = from;
    loop {
        if ctx.s.messages[checked..].iter().any(|(_, m)| labelled_diagnostics(m, uri, version)) {
            return;
        }
        checked = ctx.s.messages.len();
        if matches!(ctx.s.recv(deadline).await, Recv::Closed | Recv::Timeout) {
            return;
        }
    }
}

/// Sends the advertised requests one at a time, so a reply always refers to
/// the version current when it was asked. No reply, or an error, is simply
/// no evidence: the rest are not sent, and the note says so. Returns why
/// the server stopped answering, when a request went unanswered.
async fn ask_all(
    ctx: &mut Ctx<'_>,
    requests: Vec<(&'static str, Value)>,
    asked: &mut Vec<Asked>,
    notes: &mut Vec<String>,
    undelivered: &mut Vec<(&'static str, String)>,
) -> Option<String> {
    let methods: Vec<&'static str> = requests.iter().map(|(m, _)| *m).collect();
    for (i, (method, params)) in requests.into_iter().enumerate() {
        match ask(ctx, method, params).await {
            Ok((a, answer)) => {
                asked.push(a);
                if let Err(e) = answer {
                    let closed = matches!(e, WaitError::Closed);
                    let why = describe_call_error(&CallError::Wait(e), ctx.cfg.request_timeout);
                    notes.push(format!("{method} went unanswered ({why}), so no more requests were sent"));
                    // The server's output closed: neither this request nor the
                    // rest of the batch could be answered, as if undelivered.
                    if closed {
                        undelivered.extend(methods[i..].iter().map(|m| (*m, format!("{m} was cut off ({why})"))));
                    }
                    return Some(format!("{method} went unanswered ({why})"));
                }
            }
            Err(e) => {
                notes.push(format!("lspcheck couldn't send {method} ({e}), so no more requests were sent"));
                // This request and the rest of the batch never reached the
                // server: lspcheck couldn't deliver them.
                undelivered.extend(methods[i..].iter().map(|m| (*m, format!("lspcheck couldn't send {m} ({e})"))));
                break;
            }
        }
    }
    None
}

/// Whether a message is a `client/registerCapability` registering the sync
/// notifications D3 depends on: a registration whose `method` is
/// `textDocument/didChange` or `textDocument/didOpen`.
fn sync_registration(m: &Message) -> bool {
    m.method() == Some("client/registerCapability")
        && m.value.pointer("/params/registrations").and_then(Value::as_array).is_some_and(|regs| {
            regs.iter().any(|r| {
                matches!(
                    r.get("method").and_then(Value::as_str),
                    Some("textDocument/didChange") | Some("textDocument/didOpen")
                )
            })
        })
}

/// The version document A is changed to.
const DOC_A2_VERSION: i64 = 42;

/// Document B's version, sent in its `didOpen`.
const DOC_B_VERSION: i64 = 7;

/// The checks the documents scenario judges: a failure before its evidence is
/// gathered leaves every one of them unjudged.
const DOCUMENTS: [&str; 6] = ["D1", "D2", "D3", "D4", "D5", "D6"];

/// An error for every documents check, `detail` saying why none could be
/// judged.
fn documents_unjudged(detail: &str) -> Vec<CheckResult> {
    DOCUMENTS.into_iter().map(|id| result("documents", id, Verdict::Error, detail)).collect()
}

/// Documents: lspcheck opens document A, asks the server's advertised
/// requests about it one at a time, and waits a while for diagnostics. Every
/// position the server sends about it must fall on a character boundary of
/// the text it refers to, in the negotiated encoding (D1), every `version`
/// its diagnostics carry for the document must be one lspcheck sent for it
/// before the notification was read (D2), and after the `didChange` lspcheck
/// sends, positions must refer to the changed text (D3). Finally it closes
/// the document and asks about documents that aren't open (D4).
///
/// A position or a version can arrive at any time (diagnostics especially),
/// so the D1 to D3 verdicts are given at the end, over everything read before
/// lspcheck sent `exit`.
async fn documents(ctx: &mut Ctx<'_>) {
    let params = documents_initialize_params(&ctx.root);
    let reply = match ctx.initialize_with(params).await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            ctx.results.extend(documents_unjudged(&format!("initialize didn't succeed: {why}")));
            return;
        }
    };
    let Kind::Response { outcome: Outcome::Result(result), .. } = &reply.kind else { unreachable!() };
    let caps = result.get("capabilities").cloned().unwrap_or(Value::Null);
    if !opens_documents(&reply) {
        let detail = "the server doesn't ask for didOpen (textDocumentSync), so lspcheck opens no document";
        for id in ["D1", "D2", "D3", "D5", "D6"] {
            ctx.report(id, Verdict::Skip, detail);
        }
        // D4 still runs: doc.txt on disk, never opened.
        let path = ctx.root.join(DOC_A_FILE);
        let _ = std::fs::write(&path, documents::doc_a());
        ctx.record_workspace();
        let uri = file_uri(&path);
        d4(ctx, &caps, false, &uri, None).await;
        leave(ctx).await;
        return;
    }
    let encoding = match negotiated_encoding(&reply, &ctx.offered) {
        Ok(e) => e,
        Err(why) => {
            for id in ["D1", "D2", "D3", "D5", "D6"] {
                ctx.report(id, Verdict::Error, why.clone());
            }
            // D4 doesn't need the encoding, and runs with the document
            // never opened, as when the server doesn't ask for didOpen.
            let path = ctx.root.join(DOC_A_FILE);
            let _ = std::fs::write(&path, documents::doc_a());
            ctx.record_workspace();
            let uri = file_uri(&path);
            d4(ctx, &caps, false, &uri, None).await;
            leave(ctx).await;
            return;
        }
    };
    let sync = documents::sync_kind(result);

    // Document A, saved in the workspace as an editor would open it.
    let path = ctx.root.join(DOC_A_FILE);
    let text = documents::doc_a();
    if let Err(e) = std::fs::write(&path, &text) {
        ctx.s.note(format!("couldn't write {}: {e}", path.display()));
    }
    ctx.record_workspace();
    let uri = file_uri(&path);
    let from = ctx.s.messages.len();
    let opened_at = ctx.s.elapsed();
    let doc = json!({"uri": uri, "languageId": "plaintext", "version": DOC_A_VERSION, "text": text});
    if let Err(e) = ctx.s.notify("textDocument/didOpen", Some(json!({"textDocument": doc}))).await {
        ctx.results.extend(documents_unjudged(&format!("lspcheck couldn't send didOpen: {e}")));
        leave(ctx).await;
        return;
    }
    let mut docs =
        vec![OpenDoc::opened(uri.clone(), Version { at: opened_at, number: DOC_A_VERSION, text: text.clone() })];

    let mut asked = Vec::new();
    let mut notes = Vec::new();
    // The document requests lspcheck couldn't deliver, or sent after the
    // server's output closed: no answer could come (D6 can't pass then).
    let mut undelivered: Vec<(&'static str, String)> = Vec::new();
    // Why the server stopped answering before D4, if it did.
    let mut stalled =
        ask_all(ctx, document_requests(&caps, &uri, &text, encoding), &mut asked, &mut notes, &mut undelivered).await;
    await_diagnostics(ctx, &uri, DOC_A_VERSION, from).await;

    // The change to version 42, the advertised way. A sync kind of None
    // sends no `didChange`, and D3 skips.
    let mut change: Option<Change> = None;
    let mut registered = false;
    // Set when the `didChange` couldn't be written: D3 is an error, and the
    // version-42 requests aren't sent, but D1 and D2 are still judged over
    // everything read, as on the normal path.
    let mut change_failed: Option<String> = None;
    if sync != SyncKind::None {
        // A dynamic registration of the sync notifications, read before the
        // change was written: lspcheck declares none but answers it with
        // success, so the server may expect another sync kind. D3 is an
        // error, and the change is still sent, so D1 and D2 keep their
        // evidence.
        registered = ctx.s.messages.iter().any(|(_, m)| sync_registration(m));
        let (changes, after) = documents::scenario_change(&text, encoding, sync);
        let change_at = ctx.s.elapsed();
        let content: Vec<Value> = changes
            .iter()
            .map(|c| match c {
                ContentChange::Full(t) => json!({"text": t}),
                ContentChange::Text { range, text } => json!({
                    "range": {
                        "start": {"line": range.start.line, "character": range.start.character},
                        "end": {"line": range.end.line, "character": range.end.character},
                    },
                    "text": text,
                }),
            })
            .collect();
        let params = json!({
            "textDocument": {"uri": uri, "version": DOC_A2_VERSION},
            "contentChanges": content,
        });
        match ctx.s.notify("textDocument/didChange", Some(params)).await {
            Ok(()) => {
                change = Some(Change {
                    at: change_at,
                    before: text.clone(),
                    after: after.clone(),
                    alternatives: documents::alternatives(&text, encoding, sync),
                });
                docs[0].versions.push(Version { at: change_at, number: DOC_A2_VERSION, text: after });
                // The same requests at version 42, with positions of the
                // changed text, one at a time as before.
                let stopped = ask_all(
                    ctx,
                    document_requests(&caps, &uri, &docs[0].versions[1].text, encoding),
                    &mut asked,
                    &mut notes,
                    &mut undelivered,
                )
                .await;
                // The latest requests say whether the server is answering
                // now: an earlier timeout it recovered from doesn't count.
                stalled = stopped;
                await_diagnostics(ctx, &uri, DOC_A2_VERSION, from).await;
            }
            Err(e) => {
                // The change didn't reach the server: D3 is an error, and the
                // version-42 requests aren't sent. D1 and D2 are still judged
                // over everything read, as on the normal path.
                change_failed = Some(format!("lspcheck couldn't send didChange: {e}"));
            }
        }
    }
    // D5: open document B, with its mix of line endings, after the version-42
    // requests and diagnostics wait, before D4's `didClose`. B is a second
    // opened document, so D1 and D2 judge its positions and publishes too; D3
    // concerns only A. B is closed before D4 runs, so D4's requests concern
    // only A and `missing.txt`, as before.
    let b_path = ctx.root.join(DOC_B_FILE);
    let b_text = documents::doc_b();
    if let Err(e) = std::fs::write(&b_path, &b_text) {
        ctx.s.note(format!("couldn't write {}: {e}", b_path.display()));
    }
    ctx.record_workspace();
    let b_uri = file_uri(&b_path);
    let b_from = ctx.s.messages.len();
    let b_opened_at = ctx.s.elapsed();
    let b_doc = json!({
        "uri": b_uri,
        "languageId": "plaintext",
        "version": DOC_B_VERSION,
        "text": b_text.clone(),
    });
    let mut b_opened = false;
    if let Err(e) = ctx.s.notify("textDocument/didOpen", Some(json!({"textDocument": b_doc}))).await {
        ctx.report("D5", Verdict::Error, format!("lspcheck couldn't send didOpen for the line-ending document: {e}"));
    } else {
        b_opened = true;
        docs.push(OpenDoc::opened(
            b_uri.clone(),
            Version { at: b_opened_at, number: DOC_B_VERSION, text: b_text.clone() },
        ));
        // The advertised requests about B, with positions on B2 and B4. A
        // stall here doesn't affect D4, which concerns only A.
        // B's requests are the latest before D4's, so they say whether the
        // server is answering when D4 starts (when any were asked).
        let asked_before = asked.len();
        let b_stalled =
            ask_all(ctx, document_requests(&caps, &b_uri, &b_text, encoding), &mut asked, &mut notes, &mut undelivered)
                .await;
        if asked.len() > asked_before {
            stalled = b_stalled;
        }
        await_diagnostics(ctx, &b_uri, DOC_B_VERSION, b_from).await;
    }
    // Close B before D4 runs, so D4's requests concern only A and missing.txt.
    // When lspcheck began closing B: from then on the server may answer
    // about it from disk, so nothing about B read later is judged. Set even
    // if the write fails partway.
    let b_closed_at = if b_opened {
        let began = ctx.s.elapsed();
        let _ = ctx.s.notify("textDocument/didClose", Some(json!({"textDocument": {"uri": b_uri}}))).await;
        Some(began)
    } else {
        None
    };
    // D4: the document is closed, so a request about it, one about a URI
    // that was never opened and doesn't exist, and a plain request, each
    // get a response, and the server keeps serving.
    let closed_at = d4(ctx, &caps, true, &uri, stalled.as_deref()).await;
    let end = leave(ctx).await;
    // D1 to D3 judge what was read while the document was open. Once
    // `didClose` is sent the server may lawfully read the file from disk,
    // whose text lspcheck doesn't track, so later positions aren't judged.
    let end = closed_at.map_or(end, |at| at.min(end));

    // Everything read before `exit` was sent: diagnostics, and the replies
    // to lspcheck's requests, however late.
    let msgs = &ctx.s.messages;
    let mut sources = Vec::new();
    let mut published = Vec::new();
    let mut answered = None;
    for (at, m) in msgs.iter().filter(|(at, _)| *at < end) {
        answered = answered.max(answer_registered(&ctx.s, *at, m));
        if m.method() == Some(PUBLISH_DIAGNOSTICS) && matches!(m.kind, Kind::Notification { .. }) {
            let params = m.value.get("params").cloned().unwrap_or(Value::Null);
            if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                // The raw value: `null` or a non-integer version isn't D2's
                // to judge, but it isn't an integer version either.
                published.push(Published {
                    uri: uri.into(),
                    version: params.get("version").cloned(),
                    read_at: *at,
                    answered,
                    place: None,
                });
            }
            sources.push(Source {
                method: PUBLISH_DIAGNOSTICS,
                found: text::positions(PUBLISH_DIAGNOSTICS, &params, None),
                asked_at: None,
                read_at: *at,
                label: params
                    .get("uri")
                    .and_then(Value::as_str)
                    .zip(params.get("version").and_then(documents::version_number))
                    .map(|(uri, version)| (uri.into(), version)),
                place: None,
            });
        }
    }
    // Every response to the request, not only the first: a duplicate is J2's
    // finding, but positions in it are still about the document.
    for a in &asked {
        let answers = msgs.iter().filter(|(at, m)| *at >= a.at && *at < end && m.response_id() == Some(&a.id));
        for (at, m) in answers {
            let Kind::Response { outcome: Outcome::Result(result), .. } = &m.kind else { continue };
            sources.push(Source {
                method: a.method,
                found: text::positions(a.method, &a.params, Some(result)),
                asked_at: Some(a.at),
                read_at: *at,
                label: None,
                place: None,
            });
        }
    }
    // What is about B and was read after B's close isn't judged, as for A.
    if let Some(at) = b_closed_at {
        documents::forget_after_close(&mut sources, &mut published, &b_uri, at);
    }
    let about_b = |s: &Source| s.found.iter().any(|f| documents::same_uri(&f.uri, &b_uri));
    let judged = documents::judge_positions(encoding, &docs, &sources);
    // Each verdict is judged by what lspcheck missed in its window, now and
    // again when the session ends (`report_judged`).
    let with_notes = |(verdict, detail): (Verdict, String)| match notes.is_empty() {
        true => (verdict, detail),
        false => (verdict, format!("{detail}; {}", notes.join("; "))),
    };
    ctx.report_judged("D1", opened_at, end, |why| with_notes(documents::judge_d1(encoding, &judged, why)));
    ctx.method_causes(documents::d1_methods(&judged));
    ctx.report_judged("D2", opened_at, end, |why| with_notes(documents::judge_d2(&docs, &published, why)));
    if let Some(detail) = change_failed {
        // The `didChange` didn't reach the server: D3 is an error. D1 and D2
        // were still judged over everything read, above.
        ctx.report("D3", Verdict::Error, detail);
    } else {
        match change {
            // The sync kind is None or absent: the client must not send
            // `didChange`, so there is no change to judge.
            None => ctx.report(
                "D3",
                Verdict::Skip,
                "the server doesn't take changes (textDocumentSync's change is 0 or absent)",
            ),
            // A dynamic registration of the sync notifications, read before
            // the change was written: the server may expect another sync
            // kind.
            Some(_) if registered => ctx.report(
                "D3",
                Verdict::Error,
                "the server registered textDocument/didChange or didOpen dynamically; lspcheck declares no dynamic registration, so the server may expect another sync kind",
            ),
            Some(change) => {
                // D1's judgements of the positions read before the change was
                // written, and of those that can only refer to the changed
                // text: a reply to a request sent after the change, or
                // diagnostics labelled with its version. A late reply to an
                // earlier request, or unlabelled diagnostics read after the
                // change, may refer to the text before it; a position invalid
                // there is D1's finding, not evidence about applying the
                // change.
                // Document A only: B is never changed.
                let after = documents::judge_positions_where(encoding, &docs[..1], &sources, |s| {
                    documents::only_after(&docs[0], s, change.at)
                });
                let failures = documents::d3_failures(encoding, &after, &change);
                ctx.report_judged("D3", change.at, end, |why| {
                    with_notes(documents::judge_d3(encoding, &after, &failures, why))
                });
                ctx.method_causes(failures.methods);
            }
        }
    }
    // D5: judged over the positions read while B was open, before its
    // `didClose` if sent. B's text is never changed, so there is no
    // after-change judgement as in D3.
    if b_opened {
        let b_end = b_closed_at.map_or(end, |at| at.min(end));
        // Document B only, while it was open.
        let b_docs: Vec<OpenDoc> = docs.iter().filter(|d| documents::same_uri(&d.uri, &b_uri)).cloned().collect();
        let judged_b =
            documents::judge_positions_where(encoding, &b_docs, &sources, |s| about_b(s) && s.read_at < b_end);
        let failures = documents::d5_failures(encoding, &b_text, &judged_b);
        ctx.report_judged("D5", b_opened_at, b_end, |why| {
            with_notes(documents::judge_d5(encoding, &judged_b, &failures, why))
        });
        ctx.method_causes(failures.methods);
    }
    // D6: selectionRange replies about open documents, judged against the
    // request's own positions with D1's candidate rule: the text current
    // when the request was sent, or one sent before the reply was read. The
    // same windows D1 uses: before A's `didClose`, and for B before B's.
    // Skipped when the server advertises no selectionRangeProvider, so no
    // request is sent.
    if !advertises(&caps, "selectionRangeProvider") {
        ctx.report(
            "D6",
            Verdict::Skip,
            "the server advertises no selectionRangeProvider, so lspcheck sends no selectionRange request",
        );
    } else {
        let mut selection: Vec<documents::SelectionReply> = Vec::new();
        // A fresh borrow, so the earlier `msgs` borrow doesn't live across
        // the mutable borrows above.
        let d6_msgs = &ctx.s.messages;
        for a in asked.iter().filter(|a| a.method == "textDocument/selectionRange") {
            let req_uri = a.params.pointer("/textDocument/uri").and_then(Value::as_str);
            let Some(doc) = docs.iter().find(|d| req_uri.is_some_and(|u| documents::same_uri(&d.uri, u))) else {
                continue;
            };
            // The same window D1 uses for this document: before its close.
            let window_end = if b_opened && req_uri.is_some_and(|u| documents::same_uri(u, &b_uri)) {
                b_closed_at.map_or(end, |at| at.min(end))
            } else {
                end
            };
            // The version current when the request was sent.
            let Some(version) = doc.versions.iter().rfind(|v| v.at <= a.at) else { continue };
            let positions = documents::request_positions(&a.params);
            for (at, m) in
                d6_msgs.iter().filter(|(at, m)| *at >= a.at && *at < window_end && m.response_id() == Some(&a.id))
            {
                let Kind::Response { outcome: Outcome::Result(result), .. } = &m.kind else { continue };
                // The texts the reply may describe, each with its own
                // clamping. This scenario keeps every text, so none is
                // missing.
                let texts = documents::candidates_for(doc, None, Some(a.at), *at);
                if let Some(r) = documents::judge_selection_candidates(
                    texts.as_deref(),
                    encoding,
                    version.number,
                    &positions,
                    result,
                ) {
                    selection.push(r);
                }
            }
        }
        // A selectionRange request lspcheck couldn't deliver leaves D6
        // without evidence it should have had: an error, unless a failure
        // was seen.
        let undelivered_selection =
            undelivered.iter().find(|(m, _)| *m == "textDocument/selectionRange").map(|(_, why)| why.clone());
        ctx.report_judged("D6", opened_at, end, |why| {
            with_notes(documents::judge_d6(&selection, why.or(undelivered_selection.as_deref())))
        });
        ctx.selection_causes(&selection);
    }
}

/// D4's request: its method, and how to build its params for a URI.
type D4Request = (&'static str, fn(&str) -> Value);

/// D4's request about a document: the first advertised of `documentSymbol`,
/// `hover` at (0,0), `foldingRange`, `documentHighlight` at (0,0) and
/// `selectionRange` at (0,0). (0,0) is a boundary in every encoding, so no
/// text model is needed.
fn d4_request(caps: &Value) -> Option<D4Request> {
    if advertises(caps, "documentSymbolProvider") {
        return Some(("textDocument/documentSymbol", |uri| json!({"textDocument": {"uri": uri}})));
    }
    if advertises(caps, "hoverProvider") {
        return Some((
            "textDocument/hover",
            |uri| json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}}),
        ));
    }
    if advertises(caps, "foldingRangeProvider") {
        return Some(("textDocument/foldingRange", |uri| json!({"textDocument": {"uri": uri}})));
    }
    if advertises(caps, "documentHighlightProvider") {
        return Some((
            "textDocument/documentHighlight",
            |uri| json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}}),
        ));
    }
    if advertises(caps, "selectionRangeProvider") {
        return Some((
            "textDocument/selectionRange",
            |uri| json!({"textDocument": {"uri": uri}, "positions": [{"line": 0, "character": 0}]}),
        ));
    }
    None
}

/// How a D4 response looks: the result (null, empty, or non-empty) or the
/// error code. The content is never judged.
fn describe_d4_outcome(m: &Message) -> String {
    let Kind::Response { outcome, .. } = &m.kind else { unreachable!("wait_response returns a response") };
    match outcome {
        Outcome::Result(Value::Null) => "result null".into(),
        Outcome::Result(Value::Array(a)) if a.is_empty() => "result (empty)".into(),
        Outcome::Result(Value::Object(o)) if o.is_empty() => "result (empty)".into(),
        Outcome::Result(_) => "result (non-empty)".into(),
        Outcome::Error { code: Some(c), .. } => format!("error {c}"),
        Outcome::Error { .. } => "an error without an integer code".into(),
        Outcome::Malformed(why) => format!("a malformed response that {why}"),
    }
}

/// D4: one advertised request about a document that isn't open (closed, or
/// never opened when `closed` is false), one about a URI that was never
/// opened and doesn't exist, and a plain request, each sent alone and
/// awaited by `--timeout`. Any result or error is lawful, including one read
/// from disk; what is judged is that a response comes, and that the server
/// keeps serving. The requests are not judged by D1 to D3: the document is
/// not open, so a reply may refer to the file on disk, which has no version
/// in lspcheck's model. `stalled` says why the server had already stopped
/// answering earlier in the scenario: then an unanswered D4 request says
/// nothing about documents that aren't open, so it is an error, not a
/// failure (a server that answers them anyway still passes).
///
/// A failure's cause names the request and whether it went unanswered or the
/// server exited or closed its output. A server that exits on `didClose`
/// may do so before or after the next request is written, so
/// both give the same cause.
async fn d4(ctx: &mut Ctx<'_>, caps: &Value, closed: bool, uri: &str, stalled: Option<&str>) -> Option<Duration> {
    let mut stalled = stalled;
    if !ctx.s.is_alive() {
        ctx.report("D4", Verdict::Error, "not judged: the server exited before the document was closed");
        return None;
    }
    let Some((method, params_for)) = d4_request(caps) else {
        ctx.report(
            "D4",
            Verdict::Skip,
            "the server advertises no request about a document (none of documentSymbolProvider, hoverProvider, \
             foldingRangeProvider, documentHighlightProvider, selectionRangeProvider)",
        );
        return None;
    };
    // When lspcheck began closing the document: from then on, the server may
    // answer from disk. Set even if the write fails partway.
    let closed_at = closed.then(|| ctx.s.elapsed());
    if closed && let Err(e) = ctx.s.notify("textDocument/didClose", Some(json!({"textDocument": {"uri": uri}}))).await {
        ctx.report("D4", Verdict::Error, format!("lspcheck couldn't send didClose: {e}"));
        return closed_at;
    }
    let t = ctx.cfg.request_timeout;
    let missing = file_uri(&ctx.root.join(MISSING_FILE));
    let (closed_label, closed_unanswered, closed_lost) = if closed {
        ("the closed document", "closed:unanswered", "closed:server-lost")
    } else {
        ("the document on disk (never opened)", "disk:unanswered", "disk:server-lost")
    };
    let mut outcomes = Vec::new();
    for (label, doc_uri, unanswered, server_lost) in [
        (closed_label, Some(uri), closed_unanswered, closed_lost),
        ("the never-opened document", Some(missing.as_str()), "missing:unanswered", "missing:server-lost"),
        ("the plain request", None, "plain:unanswered", "plain:server-lost"),
    ] {
        let (m, params) = match doc_uri {
            Some(u) => (method, params_for(u)),
            None => (PROBE, json!({})),
        };
        let since = ctx.s.elapsed();
        match ask(ctx, m, params).await {
            Ok((_, Ok(reply))) => {
                outcomes.push(format!("{label} got {}", describe_d4_outcome(&reply)));
                // It is answering again, whatever happened before.
                stalled = None;
            }
            Ok((_, Err(e))) => {
                let waited = ctx.s.elapsed();
                let mut what = format!("{label} went unanswered ({})", describe_call_error(&CallError::Wait(e), t));
                if let Some(why) = stalled {
                    ctx.report(
                        "D4",
                        Verdict::Error,
                        format!("not judged: {what}, but the server had already stopped answering ({why})"),
                    );
                    return closed_at;
                }
                // An exit status may lag behind a closed pipe. A child can
                // also keep the pipe open, so check for an exit at timeout
                // without extending the request's wait.
                let grace = if e == WaitError::Closed { ctx.cfg.exit_timeout } else { Duration::ZERO };
                let status = ctx.s.wait_exit(Instant::now() + grace).await;
                if let Some(status) = status {
                    what = format!("{what}; the server exited with {}", session::describe_status(status));
                }
                let lost = e == WaitError::Closed || status.is_some();
                ctx.fail_absent_between("D4", since, waited, what);
                ctx.cause(if lost { server_lost } else { unanswered });
                return closed_at;
            }
            Err(e) => {
                let unsent = format!("{label}: lspcheck couldn't send it");
                let (verdict, detail) = match (stalled, closed) {
                    (Some(why), _) => (
                        Verdict::Error,
                        format!("not judged: {unsent} ({e}), but the server had already stopped answering ({why})"),
                    ),
                    (None, false) => (Verdict::Error, format!("{unsent} ({e})")),
                    (None, true) => match lost_after_write(ctx, &format!("{m} ({label})"), &e).await {
                        Lost::Gone(why) => (Verdict::Fail, format!("{unsent}: {why} after didClose")),
                        Lost::Uninspected(why) => (
                            Verdict::Error,
                            format!(
                                "{unsent} ({e}), and lspcheck stopped reading the server's output, so it can't tell \
                                 whether the server survived: {why}"
                            ),
                        ),
                        Lost::Undelivered(why) => (Verdict::Error, format!("{why}, and the server didn't exit")),
                        Lost::AfterWithheld(why) => {
                            (Verdict::Error, format!("{unsent}: {why}, so it isn't held against the server"))
                        }
                    },
                };
                ctx.report("D4", verdict, detail);
                // Only a loss seen after didClose fails here.
                ctx.cause(server_lost);
                return closed_at;
            }
        }
    }
    ctx.pass_with("D4", format!("all three answered: {}", outcomes.join("; ")));
    closed_at
}

/// End of input without exit, as when the editor goes away.
async fn end_of_input(ctx: &mut Ctx<'_>) {
    if let Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) =
        ctx.initialize().await
    {
        return ctx.report("L8", Verdict::Error, format!("initialize didn't succeed: {why}"));
    }
    if !ctx.s.is_alive() {
        return ctx.report("L8", Verdict::NotExercised, "the server exited before its input ended");
    }
    ctx.s.close_stdin();
    let wait = ctx.cfg.exit_timeout;
    match ctx.s.wait_exit(Instant::now() + wait).await {
        Some(_) => ctx.pass("L8"),
        None => ctx.fail("L8", format!("still running {} s after its stdin closed", seconds(wait))),
    }
}

/// Waits for the server to exit after the `exit` lspcheck has just sent, and
/// judges `id`: it should exit with status `code` by the deadline. lspcheck
/// can tell only if it saw the exit by then, or saw the server still running
/// a whole exit timeout after it went quiet ([`Session::serve_after_exit`]).
/// Such a server fails only if it can't have been waiting on lspcheck, which
/// is known once the session has ended ([`Recheck::StillRunning`]).
async fn judge_exit(ctx: &mut Ctx<'_>, id: &'static str, code: i32) {
    let sent = ctx.s.elapsed();
    let waited = seconds(ctx.cfg.exit_timeout);
    let after = |at: Duration| format!("{} s after exit", seconds_3(at.saturating_sub(sent)));
    match ctx.s.serve_after_exit(ctx.cfg.exit_timeout).await {
        ExitWait::Exited(status) if status.code() == Some(code) => ctx.pass(id),
        ExitWait::Exited(status) => {
            ctx.fail(id, format!("exited with {}", session::describe_status(status)));
            ctx.cause("wrong-status");
        }
        ExitWait::Running(quiet) => {
            let running = format!("still running {}", after(quiet.seen));
            let detail = match &quiet.after {
                None => format!("{running}, quiet on stdout throughout"),
                Some(what) => format!(
                    "{running}, and quiet on stdout for {} s since {what}",
                    seconds_3(quiet.seen.saturating_sub(quiet.since))
                ),
            };
            ctx.fail(id, detail);
            ctx.cause("still-running");
            let r = ctx.results.last_mut().expect("just reported");
            r.unless_missed = Some(Recheck::StillRunning(quiet));
        }
        ExitWait::Busy { at, what } => ctx.report(
            id,
            Verdict::Error,
            format!(
                "inconclusive: {what} only {}, past the {waited} s deadline, so the server may have been waiting on \
                 lspcheck until then",
                after(at)
            ),
        ),
        ExitWait::Unseen { running, exited, status } => {
            // Seen running past the deadline, it hadn't been quiet for a
            // whole timeout yet, or lspcheck would have looked.
            let why = if running.is_some_and(|at| at >= sent + ctx.cfg.exit_timeout) {
                format!("but before it had been quiet for {waited} s, so it may have been waiting on lspcheck")
            } else {
                "so it can't tell whether it exited in time".into()
            };
            let running = match running {
                Some(at) if at >= sent => format!("last saw it running {}", after(at)),
                _ => "didn't see it running after exit".into(),
            };
            ctx.report(
                id,
                Verdict::Error,
                format!(
                    "inconclusive: it exited with {}, but lspcheck {running} and saw that it had exited only {}, \
                     past the {waited} s deadline, {why}",
                    session::describe_status(status),
                    after(exited)
                ),
            );
        }
        ExitWait::Unknown => ctx.report(
            id,
            Verdict::Error,
            format!("inconclusive: lspcheck couldn't tell whether it was still running {waited} s after exit"),
        ),
    }
}

/// Why a server lspcheck saw still running after `exit`, a whole timeout
/// after it went quiet at Q (`quiet.since`), may have been waiting on
/// lspcheck all that time, if it may: judged once the session has ended,
/// from when lspcheck last read its stdout, its requests and messages, and
/// why lspcheck may have missed some of its output up to the look.
///
/// It had all it needed by Q if lspcheck read nothing of its stdout after Q
/// (a pipe is first in, first out, so every request it ever wrote was read
/// by then, and it wasn't blocked writing more), answered every request in
/// full by Q, and missed nothing that could have held a request: no frame
/// lost or unreadable, no inspection stopped, and no message that isn't
/// JSON-RPC, which lspcheck doesn't answer. `exit` was written before Q.
fn unquiet(
    quiet: &Quiet,
    last_read: Option<Duration>,
    requests: &[ServerRequest],
    messages: &[(Duration, Message)],
    missed: Option<String>,
) -> Option<String> {
    let after = |at: Duration| format!("{} s after exit", seconds_3(at.saturating_sub(quiet.sent)));
    let timeout = quiet.due.saturating_sub(quiet.sent);
    if quiet.since > quiet.due {
        return Some(format!(
            "lspcheck was still handling its output {}, past the {} s deadline",
            after(quiet.since),
            seconds(timeout)
        ));
    }
    if quiet.seen < quiet.since + timeout {
        return Some(format!(
            "lspcheck saw it running only {}, less than {} s after it went quiet",
            after(quiet.seen),
            seconds(timeout)
        ));
    }
    if let Some(read) = last_read.filter(|&at| at > quiet.since) {
        return Some(format!(
            "lspcheck read more of its stdout {}, after it had gone quiet {}",
            after(read),
            after(quiet.since)
        ));
    }
    if let Some(r) = requests.iter().find(|r| r.answered_at.is_none_or(|at| at > quiet.since)) {
        return Some(match r.answered_at {
            Some(at) => format!("lspcheck finished answering its {} request {} only {}", r.method, r.id, after(at)),
            None => format!("lspcheck never finished answering its {} request {}", r.method, r.id),
        });
    }
    if missed.is_some() {
        return missed;
    }
    messages.iter().find_map(|(_, m)| match &m.kind {
        Kind::Invalid(why) => {
            Some(format!("it sent a message that isn't JSON-RPC ({why}), which lspcheck doesn't answer"))
        }
        _ => None,
    })
}

/// exit without shutdown.
async fn exit_without_shutdown(ctx: &mut Ctx<'_>) {
    match ctx.initialize().await {
        Ok(_) => {}
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            return ctx.report("L7", Verdict::Error, format!("initialize didn't succeed: {why}"));
        }
    }
    // A status the process reached before exit says nothing about exit.
    if !ctx.s.is_alive() {
        let how = ctx
            .s
            .wait_exit(Instant::now())
            .await
            .map_or(String::new(), |status| format!(" with {}", session::describe_status(status)));
        return ctx.report("L7", Verdict::NotExercised, format!("the server exited{how} before exit was sent"));
    }
    if let Err(e) = ctx.s.notify("exit", None).await {
        return ctx.report("L7", Verdict::Error, format!("could not send exit: {e}"));
    }
    judge_exit(ctx, "L7", 1).await;
}

/// A request every server answers: an unknown method gets MethodNotFound
/// (J4). The framing checks ask only whether a response arrived.
const PROBE: &str = "lspcheck/probe";
/// The pause between the pieces of a split write, so that a server reading
/// promptly sees each piece on its own.
const SPLIT_PAUSE: Duration = Duration::from_millis(10);
/// Text with 2-, 3- and 4-byte UTF-8 characters and a combining mark.
const MULTIBYTE: &str = "é ñ ü · € 中文 · 😀 𝄞 · e\u{301}";

/// How one framing variant went.
enum Probe {
    /// Every request it carried was answered.
    Answered,
    /// A response that should have come didn't: why, and when lspcheck began
    /// sending what should have been answered.
    Missing(String, Duration),
    /// lspcheck couldn't deliver it.
    Unsent(String),
}

fn frame(value: &Value) -> Vec<u8> {
    transport::encode(&serde_json::to_vec(value).expect("JSON values serialize"))
}

/// Writes `bytes`, which hold [`PROBE`] requests with `ids`, as separate writes cut at
/// `cuts`, and waits for every response, all by one deadline.
async fn exchange(ctx: &mut Ctx<'_>, ids: &[Id], bytes: &[u8], cuts: &[usize]) -> Probe {
    let since = ctx.s.elapsed();
    let t = ctx.cfg.request_timeout;
    let deadline = Instant::now() + t;
    let started = ctx.s.messages.len();
    for (i, id) in ids.iter().enumerate() {
        if let Err(e) = ctx.s.begin_request(id, PROBE, deadline).await {
            ids[..i].iter().for_each(|id| ctx.s.abort_request(id));
            return Probe::Unsent(e.to_string());
        }
    }
    if let Err(e) = ctx.s.write_split(bytes, cuts, SPLIT_PAUSE, deadline).await {
        ids.iter().for_each(|id| ctx.s.abort_request(id));
        return Probe::Unsent(e.to_string());
    }
    let (mut missing, mut why) = (0, None);
    for id in ids {
        if let Err(e) = ctx.s.wait_response(id, deadline).await {
            missing += 1;
            why.get_or_insert(e);
        }
    }
    let Some(e) = why else { return Probe::Answered };
    let what = match e {
        WaitError::Timeout => format!("no response within {} s", seconds(t)),
        WaitError::Closed => "the server closed its stdout without responding".into(),
    };
    let mut detail =
        if ids.len() > 1 { format!("{missing} of {} requests went unanswered: {what}", ids.len()) } else { what };
    // A server that couldn't read a frame often says so with an error whose id is null.
    if let Some(Kind::Response { outcome, .. }) = ctx.s.messages[started..]
        .iter()
        .map(|(_, m)| &m.kind)
        .find(|k| matches!(k, Kind::Response { id: Id::Null, .. }))
    {
        detail = format!("{detail}; the server sent {} with id null", describe_outcome(outcome));
    }
    Probe::Missing(detail, since)
}

enum StepFailure {
    /// The server exited. `window` is when lspcheck waited for the plain
    /// request it had delivered, if it had: output it couldn't read then may
    /// have held the answer.
    Exited {
        why: String,
        window: Option<(Duration, Duration)>,
    },
    Unanswered {
        detail: String,
        since: Duration,
    },
    Unsent(String),
}

/// Whether the server still answers a plain request after a variant that
/// didn't pass; if not, why the rest of the scenario can't be judged.
async fn back_in_step_result(ctx: &mut Ctx<'_>, after: &str) -> Result<(), StepFailure> {
    if !ctx.s.is_alive() {
        return Err(StepFailure::Exited { why: format!("the server exited after {after}"), window: None });
    }
    let t = ctx.cfg.request_timeout;
    let since = ctx.s.elapsed();
    let result = ctx.s.call(PROBE, Some(json!({})), t).await;
    // A closed pipe usually means the server is exiting; give that a moment
    // to be seen, so the reason given is the real one.
    let waited = ctx.s.elapsed();
    if matches!(result, Err(CallError::Write(WriteError::Closed) | CallError::Wait(WaitError::Closed)))
        && let Some(status) = ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await
    {
        let delivered = matches!(result, Err(CallError::Wait(_)));
        return Err(StepFailure::Exited {
            why: format!("the server exited after {after} ({})", session::describe_status(status)),
            window: delivered.then_some((since, waited)),
        });
    }
    match result {
        Ok(_) => Ok(()),
        Err(e @ CallError::Wait(_)) => Err(StepFailure::Unanswered {
            detail: format!(
                "after {after}, a plain request went unanswered ({}), so the input may be out of step",
                describe_call_error(&e, t)
            ),
            since,
        }),
        Err(e) => Err(StepFailure::Unsent(format!("after {after}, lspcheck couldn't send a plain request ({e})"))),
    }
}

async fn back_in_step(ctx: &mut Ctx<'_>, after: &str) -> Option<String> {
    match back_in_step_result(ctx, after).await {
        Ok(()) => None,
        Err(StepFailure::Exited { why, .. } | StepFailure::Unsent(why)) => Some(why),
        Err(StepFailure::Unanswered { detail, .. }) => Some(detail),
    }
}

/// Reports a framing variant. Returns why the stream can no longer be
/// trusted, if it can't.
async fn settle(ctx: &mut Ctx<'_>, id: &str, what: &str, outcome: Probe) -> Option<String> {
    match outcome {
        Probe::Answered => {
            ctx.pass(id);
            return None;
        }
        Probe::Missing(why, since) => ctx.fail_absent(id, since, format!("{what}: {why}")),
        Probe::Unsent(why) => ctx.report(id, Verdict::Error, format!("{what}: {why}")),
    }
    back_in_step(ctx, &format!("{id} didn't pass")).await
}

/// Initializes and checks that a plain request is answered, the baseline the
/// framing variants are compared with. Returns whether the server asks for
/// `didOpen`, or `None` once every check in `checks` has been reported.
async fn framing_start(ctx: &mut Ctx<'_>, checks: &[&str]) -> Option<bool> {
    let opens_documents = match ctx.initialize().await {
        Ok(reply) => opens_documents(&reply),
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            for id in checks {
                ctx.report(id, Verdict::Error, format!("initialize didn't succeed: {why}"));
            }
            return None;
        }
    };
    let t = ctx.cfg.request_timeout;
    if let Err(e) = ctx.s.call(PROBE, Some(json!({})), t).await {
        let (verdict, why) = match &e {
            CallError::Write(_) => (Verdict::Error, format!("lspcheck couldn't send a plain request: {e}")),
            CallError::Wait(_) => {
                let why = format!(
                    "a plain request sent whole went unanswered ({}), so the variants have nothing to compare with",
                    describe_call_error(&e, t)
                );
                match ctx.s.incomplete() {
                    Some(limit) => (Verdict::Error, format!("inconclusive, because {limit}: {why}")),
                    None => (Verdict::NotExercised, why),
                }
            }
        };
        let waited = ctx.s.elapsed();
        for id in checks {
            ctx.report(id, verdict, why.clone());
            // Not exercised because the reply never came: unless lspcheck
            // finds at the end that it missed something that could have held it.
            ctx.unless_missed(Duration::ZERO, waited, Verdict::Error, format!("inconclusive, because {MISSED}: {why}"));
        }
        return None;
    }
    Some(opens_documents)
}

/// Variations on how the client frames its input. A plain request answered
/// first shows the server answers probes at all; each variant is then judged
/// only while the stream is known to be in step.
async fn framing(ctx: &mut Ctx<'_>) {
    const CHECKS: [&str; 3] = ["F4", "F3", "F5"];
    let Some(opens_documents) = framing_start(ctx, &CHECKS).await else { return };
    let t = ctx.cfg.request_timeout;

    let probe = |ctx: &mut Ctx<'_>, params: Value| {
        let id = ctx.s.fresh_id();
        let body = serde_json::to_vec(&message::request(&id, PROBE, Some(params))).expect("JSON values serialize");
        (id, body)
    };
    let mut broken: Option<String> = None;
    let skip = |ctx: &mut Ctx<'_>, id: &str, broken: &Option<String>| match broken {
        Some(why) => {
            ctx.report(id, Verdict::Error, format!("not judged: {why}"));
            true
        }
        None => false,
    };

    // F4: two requests and a notification in one write.
    if !skip(ctx, "F4", &broken) {
        let (a, first) = probe(ctx, json!({}));
        let (b, second) = probe(ctx, json!({}));
        let mut bytes = transport::encode(&first);
        bytes.extend(frame(&message::notification("$/setTrace", Some(json!({"value": "off"})))));
        bytes.extend(transport::encode(&second));
        let outcome = exchange(ctx, &[a, b], &bytes, &[]).await;
        broken = settle(ctx, "F4", "two requests and a notification written in one write", outcome).await;
    }

    // F3, first part: every header byte in its own write, the body cut at seeded points.
    let mut split_read = false;
    if !skip(ctx, "F3", &broken) {
        let (id, body) = probe(ctx, json!({"text": "written in pieces"}));
        let bytes = transport::encode(&body);
        let header = bytes.len() - body.len();
        let seed = session::random_u64();
        let mut body_cuts: Vec<usize> =
            (0..3).map(|i| header + 1 + ((seed >> (i * 16)) as usize % (body.len() - 1))).collect();
        body_cuts.sort_unstable();
        body_cuts.dedup();
        let cuts: Vec<usize> = (1..=header).chain(body_cuts.iter().copied()).collect();
        let what = format!(
            "a request written in {} pieces (each header byte alone, then the body cut at bytes {body_cuts:?})",
            cuts.len() + 1
        );
        ctx.s.note(format!("F3: {what}"));
        match exchange(ctx, &[id], &bytes, &cuts).await {
            Probe::Answered => split_read = true,
            outcome => broken = settle(ctx, "F3", &what, outcome).await,
        }
    }

    // F5: a document with multibyte characters, if the server asks for
    // didOpen, then a request that also has some.
    let mut f5_passed = false;
    if !skip(ctx, "F5", &broken) {
        let opened = if opens_documents {
            let path = ctx.root.join(UTF8_FILE);
            let text = format!("ASCII line\n{MULTIBYTE}\nlast line\n");
            let _ = std::fs::write(&path, &text);
            ctx.record_workspace();
            let doc = json!({"uri": file_uri(&path), "languageId": "plaintext", "version": 1, "text": text});
            ctx.s.notify("textDocument/didOpen", Some(json!({"textDocument": doc}))).await.map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        let outcome = match opened {
            Err(e) => Probe::Unsent(format!("didOpen: {e}")),
            Ok(()) => {
                let (id, body) = probe(ctx, json!({"text": MULTIBYTE}));
                exchange(ctx, &[id], &transport::encode(&body), &[]).await
            }
        };
        f5_passed = matches!(outcome, Probe::Answered);
        if f5_passed && !opens_documents {
            ctx.pass_with("F5", "the server doesn't ask for didOpen, so only a request with such characters was sent");
        } else {
            let what = if opens_documents {
                "a didOpen whose text has 2-, 3- and 4-byte UTF-8 characters, then a request with some too"
            } else {
                "a request with 2-, 3- and 4-byte UTF-8 characters (no didOpen: the server doesn't ask for it)"
            };
            broken = settle(ctx, "F5", what, outcome).await;
        }
    }

    // Output with non-ASCII text for F2: a response must echo this string
    // id. Sent only once the server is known to read such input.
    if f5_passed {
        let id = Id::Str(format!("lspcheck-é😀-{}", session::random_u64() % 1_000_000_000));
        let deadline = Instant::now() + t;
        let answered = ctx.s.request_with_id(&id, PROBE, Some(json!({"text": MULTIBYTE}))).await.is_ok()
            && ctx.s.wait_response(&id, deadline).await.is_ok();
        if !answered {
            broken = back_in_step(ctx, "a request with a non-ASCII string id went unanswered").await;
        }
    }

    // F3, second part: writes that end inside multibyte characters. If F5
    // passed, the stream is in step and multibyte input is read correctly.
    if split_read && !f5_passed {
        ctx.pass_with("F3", "the part that splits multibyte characters wasn't run, because F5 didn't pass");
    } else if let (true, Some(why)) = (split_read, &broken) {
        ctx.pass_with("F3", format!("the part that splits multibyte characters wasn't run: {why}"));
    } else if split_read {
        let (id, body) = probe(ctx, json!({"text": MULTIBYTE}));
        let bytes = transport::encode(&body);
        let header = bytes.len() - body.len();
        let text = String::from_utf8_lossy(&body).into_owned();
        // Inside a 2-, a 3- and a 4-byte character (twice).
        let cuts: Vec<usize> = [("é", 1), ("€", 2), ("😀", 1), ("😀", 3)]
            .iter()
            .filter_map(|(c, k)| text.find(c).map(|at| header + at + k))
            .collect();
        let what = format!("a request with multibyte characters written in pieces cut inside them, at {cuts:?}");
        ctx.s.note(format!("F3: {what}"));
        let outcome = exchange(ctx, &[id], &bytes, &cuts).await;
        broken = settle(ctx, "F3", &what, outcome).await;
    }

    // Leave politely so the server isn't killed mid-thought.
    if broken.is_none() && ctx.s.call("shutdown", None, t).await.is_ok() {
        let _ = ctx.s.notify("exit", None).await;
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
}

/// F6 and F7: a request with a Content-Type header, in the current and the
/// legacy spelling. They have a server of their own, because a server that
/// refuses this optional header often exits, and in the framing scenario that
/// would leave its variants undecided (or theirs leave these undecided).
async fn content_type(ctx: &mut Ctx<'_>) {
    const CHECKS: [&str; 2] = ["F6", "F7"];
    if framing_start(ctx, &CHECKS).await.is_none() {
        return;
    }
    let t = ctx.cfg.request_timeout;
    let mut broken: Option<String> = None;
    for (check, charset) in [("F6", "utf-8"), ("F7", "utf8")] {
        if let Some(why) = &broken {
            ctx.report(check, Verdict::Error, format!("not judged: {why}"));
            continue;
        }
        let value = format!("application/vscode-jsonrpc; charset={charset}");
        let id = ctx.s.fresh_id();
        let body = serde_json::to_vec(&message::request(&id, PROBE, Some(json!({})))).expect("JSON values serialize");
        let bytes = transport::encode_with_type(&body, &value);
        let outcome = exchange(ctx, &[id], &bytes, &[]).await;
        broken = settle(ctx, check, &format!("a request with Content-Type: {value}"), outcome).await;
    }

    // Leave politely so the server isn't killed mid-thought.
    if broken.is_none() && ctx.s.call("shutdown", None, t).await.is_ok() {
        let _ = ctx.s.notify("exit", None).await;
        let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    }
}

/// Whether the server asks for didOpen and didClose: a sync kind other than
/// None, or `openClose: true`. Without it the client mustn't send them. A
/// numeric `textDocumentSync` is read as an integer however it is spelled.
fn opens_documents(reply: &Message) -> bool {
    let Kind::Response { outcome: Outcome::Result(result), .. } = &reply.kind else { return false };
    match result.pointer("/capabilities/textDocumentSync") {
        Some(Value::Number(kind)) => crate::message::integer_value(kind).is_some_and(|k| k > 0),
        Some(Value::Object(options)) => options.get("openClose") == Some(&Value::Bool(true)),
        _ => false,
    }
}

/// The cap on everything the mutation scenario writes, automatic answers to
/// the server's requests included ([bounds](../docs/source-mutations.md#bounds)).
pub const MUTATION_BYTES: u64 = 64 * 1024 * 1024;
/// What a case reserves for each request it may send, beyond its document's URI.
const REQUEST_RESERVE: u64 = 2048;
/// What a case reserves for `shutdown` and `exit`.
const SHUTDOWN_RESERVE: u64 = 1024;
const RESTORE_MARGIN: u64 = 64;

fn mutation_case_deadline(now: Instant, run_deadline: Instant, case_budget: Duration) -> Option<Instant> {
    let deadline = now + case_budget;
    (deadline <= run_deadline).then_some(deadline)
}

/// A seed document as the mutation scenario holds it.
struct SeedDoc {
    name: String,
    uri: String,
    language_id: String,
    clean: String,
    current: String,
    version: i64,
    /// When lspcheck began writing the current version.
    version_at: Duration,
}

/// One request the mutation scenario sent, and its fate.
struct StepRequest {
    id: Id,
    method: &'static str,
    /// Its params, for the positions D1 and D6 read in its replies.
    params: Value,
    /// The case it was sent in: a step's request or a recovery poll. `None`
    /// for a baseline probe, sent before the first mutation, which M2
    /// doesn't judge.
    case: Option<u64>,
    at: Duration,
    deadline_at: Duration,
    outcome: StepOutcome,
}

impl StepRequest {
    /// Where it was sent, for a detail.
    fn place(&self) -> String {
        match self.case {
            Some(k) => format!("case {k}"),
            None => "the baseline".into(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StepOutcome {
    /// A response; the error code, when it was an error.
    Answered(Option<i64>),
    /// No response by its deadline.
    Unanswered,
    /// Still pending when the server exited or closed its output (M1's).
    Gone,
    /// Output inspection stopped or queued output couldn't be fully drained.
    Uninspected(String),
    /// lspcheck couldn't deliver it.
    Undelivered(String),
}

/// How the mutation scenario lost the server, if it did.
enum Lost {
    /// The server exited or closed its output: M1's failure.
    Gone(String),
    /// lspcheck stopped reading the server's output.
    Uninspected(String),
    /// A write lspcheck couldn't finish, with no exit seen.
    Undelivered(String),
    /// The server exited or closed its output, first seen after lspcheck
    /// had left one of its requests unanswered at the written-bytes cap.
    AfterWithheld(String),
}

/// What lspcheck saw become of the server, given whether it had already
/// withheld an answer before it looked: an exit or end of output a server
/// left waiting may have come to isn't held against it.
fn unless_withheld(how: Lost, withheld: bool) -> Lost {
    match how {
        Lost::Gone(why) if withheld => Lost::AfterWithheld(format!(
            "{why} after lspcheck had left one of its requests unanswered at the written-bytes cap"
        )),
        how => how,
    }
}

/// Why the mutation scenario stops for the written-bytes cap before writing
/// `next` more bytes at `place`, if it must: it left an answer to one of the
/// server's requests unwritten, or the answers it wrote left too little room.
fn answers_capped(s: &Session, next: u64, place: &str) -> Option<String> {
    let why = match s.answer_withheld() {
        Some((_, why)) => why.clone(),
        None if !s.fits(next) => format!("they left too little room for the {next} bytes of {place}"),
        None => return None,
    };
    Some(format!(
        "answers to the server's requests reached the scenario's written-bytes cap of {} MiB before {place}: {why}",
        MUTATION_BYTES / (1024 * 1024)
    ))
}

/// When lspcheck registered the request `m`, read at `at`, answers, if it
/// is a response to one registered before it was read: the server had read
/// everything lspcheck wrote before that request ([`Published::answered`]).
fn answer_registered(s: &Session, at: Duration, m: &Message) -> Option<Duration> {
    s.registered_at(m.response_id()?).filter(|registered| *registered <= at)
}

/// What the mutation scenario gathers for the checks it extends, D1, D2, D6
/// and K1 ([design](../docs/source-mutations.md#verdict-rules)): the
/// versions it sent, and the evidence judged so far.
///
/// Only the latest [`documents::KEPT_TEXTS`] texts of each document are
/// kept, so what the server sent is judged before each new version is
/// recorded, while the texts it may refer to are still there. Whatever may
/// refer to a text already dropped isn't judged, and is counted.
struct Extended {
    encoding: Encoding,
    /// Every version of each seed document lspcheck began sending, in the
    /// order of the scenario's seed documents, with the latest texts.
    docs: Vec<OpenDoc>,
    /// When lspcheck began writing the first `didOpen`, once it had.
    opened_at: Option<Duration>,
    /// When each case began, in order.
    cases: Vec<(Duration, u64)>,
    /// How many of the session's messages have been judged.
    judged_to: usize,
    /// The step requests by id, as an index into the scenario's list, and
    /// how many of that list are indexed.
    by_id: HashMap<Id, usize>,
    indexed: usize,
    /// D1's judgements so far.
    positions: documents::Judged,
    /// D2's evidence: the diagnostics notifications read.
    published: Vec<Published>,
    /// When lspcheck registered the latest request answered so far.
    answered: Option<Duration>,
    /// D6's judgements so far.
    selection: Vec<documents::SelectionReply>,
    /// The case each of [`Extended::published`] was read in.
    published_cases: Vec<Option<u64>>,
    /// The cases whose replies or publishes D1 or D6 found at fault.
    troubles: Vec<Trouble>,
    /// What may excuse a K1 MethodNotFound.
    withdrawable: Withdrawable,
}

impl Extended {
    fn new(encoding: Encoding, uris: impl Iterator<Item = String>) -> Extended {
        Extended {
            encoding,
            docs: uris.map(|uri| OpenDoc { uri, ..OpenDoc::default() }).collect(),
            opened_at: None,
            cases: Vec::new(),
            judged_to: 0,
            by_id: HashMap::new(),
            indexed: 0,
            positions: documents::Judged::default(),
            published: Vec::new(),
            answered: None,
            selection: Vec::new(),
            published_cases: Vec::new(),
            troubles: Vec::new(),
            withdrawable: Withdrawable::default(),
        }
    }

    /// Records version `number` of seed document `d`, with its text, from
    /// when lspcheck began writing it, after judging what was read before:
    /// recording it may drop the oldest text. A write that fails partway
    /// still counts as sent, since the server may have read it, and a
    /// version counted as sent can't make a check fail.
    fn record(&mut self, s: &Session, asked: &[StepRequest], d: usize, at: Duration, number: i64, text: String) {
        self.judge(s, asked, None);
        self.opened_at.get_or_insert(at);
        self.docs[d].push(Version { at, number, text }, documents::KEPT_TEXTS);
    }

    /// The case in progress when something was read.
    fn case_number_at(&self, at: Duration) -> Option<u64> {
        self.cases.iter().rfind(|(began, _)| *began <= at).map(|(_, k)| *k)
    }

    /// The case in progress when something was read, for a detail.
    fn case_at(&self, at: Duration) -> String {
        match self.case_number_at(at) {
            Some(k) => format!("case {k}"),
            None => "before the first case".into(),
        }
    }

    /// Judges `source`'s positions for D1, noting `case` if any is inside a character.
    fn judge_positions(&mut self, source: &Source, case: Option<u64>) {
        let before = self.positions.invalid.len();
        documents::judge_source(&mut self.positions, self.encoding, &self.docs, source);
        if let Some(case) = case.filter(|_| self.positions.invalid.len() > before) {
            self.troubles.push(Trouble::new(case, "D1", Verdict::Fail, source.method));
        }
    }

    /// Judges the messages read since the last call. Positions and selection
    /// ranges use D1's candidate rule; only what was read before `end` (when
    /// given) counts for D1, D2 and D6.
    fn judge(&mut self, s: &Session, asked: &[StepRequest], end: Option<Duration>) {
        let msgs = &s.messages;
        for (i, a) in asked.iter().enumerate().skip(self.indexed) {
            self.by_id.insert(a.id.clone(), i);
        }
        self.indexed = asked.len();
        let before_end = |at: Duration| end.is_none_or(|end| at < end);
        for (at, m) in &msgs[self.judged_to..] {
            let at = *at;
            self.answered = self.answered.max(answer_registered(s, at, m));
            if m.method() == Some(PUBLISH_DIAGNOSTICS) && matches!(m.kind, Kind::Notification { .. }) && before_end(at)
            {
                let params = m.value.get("params").cloned().unwrap_or(Value::Null);
                let place = Some(self.case_at(at));
                let case = self.case_number_at(at);
                if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                    let version = params.get("version").cloned();
                    self.published.push(Published {
                        uri: uri.into(),
                        version,
                        read_at: at,
                        answered: self.answered,
                        place: place.clone(),
                    });
                    self.published_cases.push(case);
                }
                let source = Source {
                    method: PUBLISH_DIAGNOSTICS,
                    found: text::positions(PUBLISH_DIAGNOSTICS, &params, None),
                    asked_at: None,
                    read_at: at,
                    label: params
                        .get("uri")
                        .and_then(Value::as_str)
                        .zip(params.get("version").and_then(documents::version_number))
                        .map(|(uri, version)| (uri.into(), version)),
                    place,
                };
                self.judge_positions(&source, case);
                continue;
            }
            // Every response with a step request's id read after it was
            // sent, not only the first: a duplicate is J2's finding, but
            // what it says still counts.
            let Some(&index) = m.response_id().and_then(|id| self.by_id.get(id)) else { continue };
            let a = &asked[index];
            if at < a.at || matches!(a.outcome, StepOutcome::Undelivered(_)) {
                continue;
            }
            let place = a.place();
            let uri = a.params.pointer("/textDocument/uri").and_then(Value::as_str);
            let Kind::Response { outcome: Outcome::Result(result), .. } = &m.kind else { continue };
            if !before_end(at) {
                continue;
            }
            let source = Source {
                method: a.method,
                found: text::positions(a.method, &a.params, Some(result)),
                asked_at: Some(a.at),
                read_at: at,
                label: None,
                place: Some(place.clone()),
            };
            self.judge_positions(&source, a.case);
            if a.method != SELECTION_RANGE {
                continue;
            }
            let Some(doc) = self.docs.iter().find(|d| uri.is_some_and(|u| documents::same_uri(&d.uri, u))) else {
                continue;
            };
            let Some((_, version)) = doc.sent().filter(|(sent, _)| *sent <= a.at).last() else { continue };
            let texts = documents::candidates_for(doc, None, Some(a.at), at);
            let positions = documents::request_positions(&a.params);
            if let Some(mut r) =
                documents::judge_selection_candidates(texts.as_deref(), self.encoding, version, &positions, result)
            {
                for f in &mut r.failures {
                    *f = format!("{place}: {f}");
                }
                if let Some(case) = a.case.filter(|_| !r.failures.is_empty()) {
                    self.troubles.push(Trouble::new(case, "D6", Verdict::Fail, SELECTION_RANGE));
                }
                self.selection.push(r);
            }
        }
        self.judged_to = msgs.len();
    }
}

/// Classifies a failed write after waiting up to `--exit-timeout`: stopped
/// inspection takes precedence over exit or EOF evidence, and without
/// either the write is undelivered.
async fn lost_after_write(ctx: &mut Ctx<'_>, what: &str, e: &WriteError) -> Lost {
    if let Some((_, why)) = ctx.s.stopped_reading() {
        return Lost::Uninspected(why);
    }
    let closed = ctx.s.stdout_closed();
    let status = ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    let withheld_before_drain = ctx.s.answer_withheld().is_some();
    ctx.s.absorb_all().await;
    if let Some((_, why)) = ctx.s.stopped_reading() {
        return Lost::Uninspected(why);
    }
    let how = match status {
        Some(status) => Lost::Gone(format!("the server exited with {}", session::describe_status(status))),
        None if ctx.s.stdout_closed() => Lost::Gone("the server closed its output".into()),
        None => Lost::Undelivered(format!("lspcheck couldn't deliver {what} ({e})")),
    };
    let withheld = if status.is_some() || closed { withheld_before_drain } else { ctx.s.answer_withheld().is_some() };
    unless_withheld(how, withheld)
}

/// What lspcheck saw when the server's output ended: lspcheck stopped
/// reading it, or the server closed it (with its exit status, if it exits
/// within `--exit-timeout`).
async fn lost_output(ctx: &mut Ctx<'_>) -> Lost {
    let withheld = ctx.s.answer_withheld().is_some();
    if let Some((_, why)) = ctx.s.stopped_reading() {
        return Lost::Uninspected(why);
    }
    let status = ctx.s.wait_exit(Instant::now() + ctx.cfg.exit_timeout).await;
    if let Some((_, why)) = ctx.s.stopped_reading() {
        return Lost::Uninspected(why);
    }
    let how = match status {
        Some(status) => Lost::Gone(format!("the server exited with {}", session::describe_status(status))),
        None => Lost::Gone("the server closed its output".into()),
    };
    unless_withheld(how, withheld)
}

/// A `didChange` notification's params.
fn did_change(uri: &str, version: i64, changes: &[ContentChange]) -> Value {
    let content: Vec<Value> = changes
        .iter()
        .map(|c| match c {
            ContentChange::Full(t) => json!({"text": t}),
            ContentChange::Text { range, text } => json!({
                "range": {
                    "start": {"line": range.start.line, "character": range.start.character},
                    "end": {"line": range.end.line, "character": range.end.character},
                },
                "text": text,
            }),
        })
        .collect();
    json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": content})
}

/// The bytes a notification takes on the wire.
fn notification_bytes(method: &str, params: &Value) -> u64 {
    frame(&message::notification(method, Some(params.clone()))).len() as u64
}

fn mutation_startup_bytes(id: &Id, params: &Value, configuration: Option<&Value>) -> u64 {
    let initialize = frame(&message::request(id, "initialize", Some(params.clone()))).len() as u64;
    let initialized = notification_bytes("initialized", &json!({}));
    let configured = configuration
        .map(|settings| notification_bytes("workspace/didChangeConfiguration", &json!({"settings": settings})))
        .unwrap_or(0);
    initialize + initialized + configured + SHUTDOWN_RESERVE
}

fn restoration_reserve<'a>(
    docs: &[SeedDoc],
    prefixes: impl Iterator<Item = (usize, &'a str, i64)>,
    encoding: Encoding,
    sync: mutation::Sync,
) -> Result<u64, mutation::InternalError> {
    let mut reserves = vec![0; docs.len()];
    for (d, text, version) in prefixes {
        let doc = &docs[d];
        if text == doc.clean {
            continue;
        }
        let change = mutation::restore_change(text, &doc.clean, encoding, sync)?;
        let params = did_change(&doc.uri, version + 1, &[change]);
        reserves[d] = reserves[d].max(notification_bytes("textDocument/didChange", &params) + RESTORE_MARGIN);
    }
    Ok(reserves.into_iter().sum())
}

fn step_outcome(
    answer: Option<(Duration, Option<i64>)>,
    deadline_at: Duration,
    server_gone: bool,
    alive_at: Option<Duration>,
    stopped_reading: Option<(Duration, String)>,
    absorbed_all: bool,
) -> StepOutcome {
    if let Some((at, code)) = answer
        && at <= deadline_at
    {
        return StepOutcome::Answered(code);
    }
    if let Some((at, why)) = stopped_reading
        && at <= deadline_at
    {
        return StepOutcome::Uninspected(why);
    }
    if alive_at.is_some_and(|at| at >= deadline_at) {
        return StepOutcome::Unanswered;
    }
    if !absorbed_all {
        return StepOutcome::Uninspected(
            "lspcheck couldn't finish reading the server's output before judging the request".into(),
        );
    }
    match (answer, server_gone) {
        (None, true) => StepOutcome::Gone,
        _ => StepOutcome::Unanswered,
    }
}

async fn observe_mutation_batch(
    s: &mut Session,
    alive_at: &mut Option<Duration>,
    until: Option<Duration>,
) -> (bool, bool) {
    let absorbed_all = match until {
        Some(at) => s.absorb(instant_at(s, at)).await,
        None => s.absorb_all().await,
    };
    let at = s.elapsed();
    let closed = s.stdout_closed();
    let exited = !s.is_alive();
    let inspected = s.stopped_reading().is_none();
    if absorbed_all && !closed && !exited && inspected {
        *alive_at = Some(at);
    }
    (absorbed_all, exited || (closed && inspected))
}

fn settle_step_request(
    s: &Session,
    request: &mut StepRequest,
    server_gone: bool,
    alive_at: Option<Duration>,
    absorbed_all: bool,
) {
    let answer = s.answered_at(&request.id).map(|at| {
        let code = match &s.answer_to(&request.id).expect("matched response").kind {
            Kind::Response { outcome: Outcome::Error { code, .. }, .. } => Some(code.unwrap_or(0)),
            _ => None,
        };
        (at, code)
    });
    request.outcome =
        step_outcome(answer, request.deadline_at, server_gone, alive_at, s.stopped_reading(), absorbed_all);
}

/// A request about to be written in a batch.
struct Ask {
    method: &'static str,
    params: Value,
}

/// How a batch of requests ended, beyond each request's own outcome.
#[derive(Default)]
struct BatchEnd {
    /// A server exit first observed during this batch.
    exit: Option<std::process::ExitStatus>,
    /// Requests written whole, excluding a final aborted write.
    written: usize,
    /// Why the written-bytes cap stopped it before every request was written.
    capped: Option<String>,
    /// How lspcheck lost the server, if it did.
    lost: Option<Lost>,
}

/// Writes `batch` back to back, each request with its own deadline,
/// `--timeout` from when its write began, capped by `until` during baseline
/// collection, then waits for each until its deadline and records it in
/// `asked` with its outcome. `case` is `None` before the first mutation.
async fn send_batch(
    ctx: &mut Ctx<'_>,
    asked: &mut Vec<StepRequest>,
    batch: Vec<Ask>,
    case: Option<u64>,
    place: &str,
    until: Option<Duration>,
) -> BatchEnd {
    let timeout = ctx.cfg.request_timeout;
    let start = asked.len();
    let exited = ctx.s.observed_exit().is_some();
    let mut deadlines = Vec::new();
    let mut failed = None;
    let mut alive_at = None;
    let mut end = BatchEnd::default();
    for Ask { method, params } in batch {
        if until.is_some_and(|at| ctx.s.elapsed() >= at) {
            break;
        }
        observe_mutation_batch(&mut ctx.s, &mut alive_at, until).await;
        let id = ctx.s.fresh_id();
        let bytes = frame(&message::request(&id, method, Some(params.clone())));
        let registration_deadline =
            until.map_or(Instant::now() + timeout, |at| instant_at(&ctx.s, at).min(Instant::now() + timeout));
        let registered = ctx.s.begin_request(&id, method, registration_deadline).await;
        // Registering took in what the server sent, answering it.
        if registered.is_ok()
            && let Some(why) = answers_capped(&ctx.s, bytes.len() as u64, &format!("{method} in {place}"))
        {
            ctx.s.abort_request(&id);
            end.capped = Some(why);
            break;
        }
        let at = ctx.s.elapsed();
        let deadline_at = until.map_or(at + timeout, |until| until.min(at + timeout));
        let deadline = instant_at(&ctx.s, deadline_at);
        let written = match registered {
            Ok(()) => {
                let written = ctx.s.write_split(&bytes, &[], Duration::ZERO, deadline).await;
                if written.is_err() {
                    ctx.s.abort_request(&id);
                }
                written
            }
            Err(e) => Err(e),
        };
        if let Err(e) = written {
            observe_mutation_batch(&mut ctx.s, &mut alive_at, until).await;
            let how = match until {
                Some(_) if ctx.s.stopped_reading().is_some() => {
                    Lost::Uninspected(ctx.s.stopped_reading().expect("inspection stopped").1)
                }
                Some(_) if ctx.s.stdout_closed() || !ctx.s.is_alive() => {
                    Lost::Gone("the server exited or closed its output during the baseline".into())
                }
                Some(_) => {
                    Lost::Undelivered(format!("lspcheck couldn't deliver {method} before the baseline deadline ({e})"))
                }
                None => lost_after_write(ctx, method, &e).await,
            };
            // A request the server exited before reading is M1's.
            let outcome = match &how {
                Lost::Gone(_) => StepOutcome::Gone,
                Lost::Uninspected(why) => StepOutcome::Uninspected(why.clone()),
                _ => StepOutcome::Undelivered(format!("lspcheck couldn't deliver {method} ({e})")),
            };
            failed = Some((StepRequest { id, method, params, case, at, deadline_at, outcome }, how));
            break;
        }
        asked.push(StepRequest { id, method, params, case, at, deadline_at, outcome: StepOutcome::Unanswered });
        deadlines.push(deadline);
    }
    end.written = deadlines.len();
    for (request, deadline) in asked[start..].iter().zip(deadlines) {
        let _ = ctx.s.wait_response(&request.id, deadline).await;
        observe_mutation_batch(&mut ctx.s, &mut alive_at, until).await;
    }
    let (absorbed_all, server_gone) = observe_mutation_batch(&mut ctx.s, &mut alive_at, until).await;
    for request in &mut asked[start..] {
        settle_step_request(&ctx.s, request, server_gone, alive_at, absorbed_all);
    }
    if let Some((request, how)) = failed {
        asked.push(request);
        end.lost = Some(how);
    } else if ctx.s.stdout_closed() || server_gone {
        end.lost = Some(lost_output(ctx).await);
    }
    // A descendant may still have read the didChange after the server
    // exited. An exit already observed then doesn't belong to this batch.
    if !exited && matches!(end.lost, Some(Lost::Gone(_))) {
        end.exit = ctx.s.observed_exit();
    }
    end
}

/// The instant at session time `at`.
fn instant_at(s: &Session, at: Duration) -> Instant {
    Instant::now() + at.saturating_sub(s.elapsed())
}

/// Reads what the server sends until session time `until`, answering its
/// requests; `stop` may end it sooner, after a message. False if the
/// server's output ended first.
async fn read_until(s: &mut Session, until: Duration, mut stop: impl FnMut(&Session) -> bool) -> bool {
    loop {
        match s.recv(instant_at(s, until)).await {
            Recv::Closed => return false,
            Recv::Timeout => return true,
            Recv::Message(_) if stop(s) => return true,
            Recv::Message(_) | Recv::Problem(_) => {}
        }
    }
}

/// How long settling waits for quiet: no `publishDiagnostics` or `$/progress`.
const SETTLE_QUIET: Duration = Duration::from_secs(1);
/// How far apart the baseline asks each probe.
const BASELINE_GAP: Duration = Duration::from_secs(1);
/// The gap after a case's first recovery poll; each gap doubles, up to [`LAST_POLL_GAP`].
const FIRST_POLL_GAP: Duration = Duration::from_millis(250);
const LAST_POLL_GAP: Duration = Duration::from_secs(2);
/// The most recovery polls one case sends ([bounds](../docs/source-mutations.md#bounds)).
const MAX_POLLS: u32 = 40;

/// When a case may send its next recovery poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextPoll {
    /// At this session time.
    Due(Duration),
    /// Not before `recovery_timeout` ends.
    Deadline,
    /// Never: [`MAX_POLLS`] were sent.
    Spent,
}

/// When the poll after `polls` recovery polls is due: the first when the
/// restoration was delivered, at `last`; each later one a gap after the
/// last poll's replies were read, at `last`, [`FIRST_POLL_GAP`] after the
/// first and doubling up to [`LAST_POLL_GAP`]. None is due at or after
/// `bound`, the end of `recovery_timeout`, or after [`MAX_POLLS`].
fn next_poll(polls: u32, last: Duration, bound: Duration) -> NextPoll {
    if polls >= MAX_POLLS {
        return NextPoll::Spent;
    }
    // Past a few doublings the gap is LAST_POLL_GAP; capping them keeps the
    // product small.
    let gap = |n: u32| (FIRST_POLL_GAP * 2u32.pow((n - 1).min(16))).min(LAST_POLL_GAP);
    let due = if polls == 0 { last } else { last + gap(polls) };
    if due < bound { NextPoll::Due(due) } else { NextPoll::Deadline }
}

/// Settles the server once the seed documents are open: waits until no
/// work-done progress it began is unfinished and no `publishDiagnostics` or
/// `$/progress` has arrived for [`SETTLE_QUIET`], within `timeout`
/// ([design](../docs/source-mutations.md#the-scenario)). Why it didn't, if
/// it didn't. An end of output is left for the next write to find.
async fn settle_server(s: &mut Session, timeout: Duration) -> Option<String> {
    let began = s.elapsed();
    let deadline = began + timeout;
    let mut quiet_since = began;
    let mut unfinished: Vec<String> = Vec::new();
    let mut seen = 0;
    loop {
        // Progress begun during initialization counts too.
        for (at, m) in &s.messages[seen..] {
            let Kind::Notification { method } = &m.kind else { continue };
            if method == PUBLISH_DIAGNOSTICS {
                quiet_since = quiet_since.max(*at);
            } else if method == "$/progress" {
                quiet_since = quiet_since.max(*at);
                let token = m.value.pointer("/params/token").map(Value::to_string).unwrap_or_default();
                match m.value.pointer("/params/value/kind").and_then(Value::as_str) {
                    Some("begin") if !unfinished.contains(&token) => unfinished.push(token),
                    Some("end") => unfinished.retain(|t| *t != token),
                    _ => {}
                }
            }
        }
        seen = s.messages.len();
        let now = s.elapsed();
        if unfinished.is_empty() && now >= quiet_since + SETTLE_QUIET {
            return None;
        }
        if now >= deadline {
            let why = if unfinished.is_empty() {
                "kept sending publishDiagnostics or $/progress".to_string()
            } else {
                format!("still had work-done progress {} unfinished", unfinished.join(", "))
            };
            return Some(format!("the server didn't settle within settle_timeout ({} s): it {why}", seconds(timeout)));
        }
        let until = if unfinished.is_empty() { (quiet_since + SETTLE_QUIET).min(deadline) } else { deadline };
        if let Recv::Closed = s.recv(instant_at(s, until)).await {
            return Some("the server's output ended while lspcheck waited for it to settle".into());
        }
    }
}

/// Whether a probe is one of the diagnostics, which `no_errors` speaks about.
fn is_diagnostics(probe: profile::Probe) -> bool {
    matches!(probe, profile::Probe::Diagnostic | profile::Probe::PublishDiagnostics)
}

/// Why a request probe isn't asked about a document.
fn unoffered(caps: &Value, probe: profile::Probe) -> String {
    let capability = match probe {
        profile::Probe::DocumentSymbol => "documentSymbolProvider",
        profile::Probe::FoldingRange => "foldingRangeProvider",
        _ => "diagnosticProvider",
    };
    if advertises(caps, capability) {
        format!("the documentSelector of {capability} doesn't select the document")
    } else {
        format!("the server doesn't advertise {capability}")
    }
}

/// A probe's answer to `request`, projected, or why there is none to compare.
fn probe_answer(s: &Session, request: &StepRequest, probe: profile::Probe, timeout: Duration) -> Result<Value, String> {
    match &request.outcome {
        StepOutcome::Answered(None) => match s.answer_to(&request.id).map(|m| &m.kind) {
            Some(Kind::Response { outcome: Outcome::Result(result), .. }) => recovery::project(probe, result)
                .ok_or_else(|| {
                    "was answered with a diagnostic report that is not full or has malformed projected fields"
                        .to_string()
                }),
            _ => Err("was answered with a malformed response (see J5)".into()),
        },
        StepOutcome::Answered(Some(code)) => Err(format!("was answered with error {code}")),
        StepOutcome::Unanswered => Err(format!("got no reply within {} s (--timeout)", seconds(timeout))),
        StepOutcome::Gone => Err("got no reply before the server exited or closed its output".into()),
        StepOutcome::Uninspected(why) | StepOutcome::Undelivered(why) => Err(format!("wasn't judged: {why}")),
    }
}

/// The seed document a labelled `publishDiagnostics` is about, and its label.
fn labelled_publish(m: &Message, docs: &[SeedDoc]) -> Option<(usize, i64)> {
    let (uri, label) = publish_label(m)?;
    Some((docs.iter().position(|doc| documents::same_uri(&doc.uri, uri))?, label))
}

/// The URI and version label of `m`, if it is a labelled `publishDiagnostics`.
fn publish_label(m: &Message) -> Option<(&str, i64)> {
    if !matches!(&m.kind, Kind::Notification { method } if method == PUBLISH_DIAGNOSTICS) {
        return None;
    }
    let params = m.value.get("params")?;
    Some((params.get("uri")?.as_str()?, params.get("version").and_then(documents::version_number)?))
}

/// A pushed-diagnostics baseline, as M3 holds the publishes labelled with
/// version 1 to it. One read after the first mutation still describes the
/// opened text, so if it differs the baseline wasn't stable, however late it
/// was read, and one lspcheck missed may have differed. That holds only while
/// the other seed documents had their opened texts too: a document's
/// diagnostics may depend on the others (imports and the like), and the
/// version label names only its own text. So a publish is held only if it
/// was read before lspcheck began writing a change to another seed document.
/// After that, even once the texts are restored, the server may lawfully
/// still publish what it worked out from a changed text. Held only to
/// `no_errors`, M3 judges whether a text has an Error, so a publish that
/// differs without one says nothing against it.
#[derive(Debug, Clone)]
pub struct PushBaseline {
    label: String,
    uri: String,
    /// When lspcheck began writing the document's `didOpen`.
    opened_at: Duration,
    /// When the baseline was taken, at the first mutation: the publishes
    /// read before it were judged then.
    taken_at: Duration,
    /// When lspcheck began writing the first change to another seed
    /// document, if it did: the publishes read from then on aren't held.
    held_until: Option<Duration>,
    baseline: Value,
    no_errors: bool,
    /// Whether the profile expects the baseline back (`expect = "baseline"`).
    expected: bool,
}

impl PushBaseline {
    /// Why the publishes labelled with version 1 in `msgs` read after the
    /// baseline was taken, and before `held_until`, don't all show it, or may
    /// not have, given what lspcheck missed of the server's output from when
    /// the document was opened to then (`missed_output_within`). Those read
    /// before were judged when it was taken: held only to `no_errors` they
    /// may differ, and an Error in one is already the disagreement before
    /// any mutation.
    fn unstable(
        &self,
        msgs: &[(Duration, Message)],
        missed_output_within: impl Fn(Duration, Duration) -> Option<String>,
    ) -> Option<String> {
        let late = "a publishDiagnostics labelled with version 1 read after the first mutation";
        let held = |at: Duration| at >= self.taken_at && self.held_until.is_none_or(|until| at < until);
        msgs.iter()
            .filter(|(at, m)| {
                held(*at)
                    && publish_label(m).is_some_and(|(uri, label)| label == 1 && documents::same_uri(&self.uri, uri))
            })
            .find_map(|(_, m)| {
                let Some(projected) = recovery::project(profile::Probe::PublishDiagnostics, &m.value["params"]) else {
                    return Some(format!("{}: {late} was malformed", self.label));
                };
                if projected == self.baseline {
                    return None;
                }
                if self.no_errors {
                    if let Some(error) = recovery::first_error(&projected) {
                        return Some(format!(
                            "the profile and the server disagree before any mutation: mutation.recovery.no_errors \
                             says the seed has no Error diagnostics, but {} has {} in {late}",
                            self.label,
                            metamodel::shorten_value(error)
                        ));
                    }
                    if !self.expected {
                        return None;
                    }
                }
                let shown = recovery::difference(&self.baseline, &projected)
                    .map(|d| {
                        format!(
                            " (it differs {})",
                            d.describe(recovery::root(profile::Probe::PublishDiagnostics), "the publish")
                        )
                    })
                    .unwrap_or_default();
                Some(format!("{}: {late} differed from the baseline{shown}", self.label))
            })
            .or_else(|| {
                missed_output_within(self.opened_at, self.held_until.unwrap_or(Duration::MAX)).map(|why| {
                    format!(
                        "{}: lspcheck may have missed a publishDiagnostics labelled with version 1 since the \
                         document was opened, because {why}",
                        self.label
                    )
                })
            })
    }
}

/// A recovery probe of one seed document with a stable baseline.
struct Stable {
    doc: usize,
    probe: profile::Probe,
    /// The probe and the document, as a detail names them.
    label: String,
    /// Its request's params; `None` for pushed diagnostics.
    params: Option<Value>,
    /// Its answer at baseline, projected.
    baseline: Value,
    baseline_window: Option<(Duration, Duration)>,
}

/// The labelled `publishDiagnostics` read about each seed document: for
/// each label, the latest, as an index into the session's messages.
#[derive(Default)]
struct PushLog {
    scanned: usize,
    latest: Vec<HashMap<i64, usize>>,
}

impl PushLog {
    /// Logs the publishes read by session time `until` since the last call,
    /// and returns each as its document, label and index.
    fn scan(&mut self, msgs: &[(Duration, Message)], docs: &[SeedDoc], until: Duration) -> Vec<(usize, i64, usize)> {
        self.latest.resize_with(docs.len(), HashMap::new);
        let mut read = Vec::new();
        while let Some((at, m)) = msgs.get(self.scanned)
            && *at <= until
        {
            if let Some((d, label)) = labelled_publish(m, docs) {
                self.latest[d].insert(label, self.scanned);
                read.push((d, label, self.scanned));
            }
            self.scanned += 1;
        }
        read
    }
}

/// What the pushed diagnostics of one stable probe showed during a case's
/// recovery: only publishes labelled with the document's current version,
/// read after lspcheck began sending it, count.
#[derive(Debug, Clone, Default)]
struct PushWatch {
    /// The latest such publish: its index in the session's messages, and when it was read.
    latest: Option<(usize, Duration)>,
    /// When one was first read that showed the probe recovered.
    matched: Option<Duration>,
    /// When those read since stopped including an Error diagnostic, if they have.
    clean_since: Option<Duration>,
    invalid: bool,
}

/// How one stable probe did after a case's restoration.
#[derive(Debug, Clone, PartialEq)]
enum ProbeEnd {
    /// Seen to satisfy the recovery comparison this long after the restoration was
    /// delivered; by its terminal probe if `terminal`. `since` is when the
    /// publish that decided it was read, if before the restoration was
    /// delivered: output lspcheck missed from then on may have superseded it.
    Recovered { after: Duration, terminal: bool, since: Option<Duration> },
    /// Seen not to: a failure, unless lspcheck missed something between
    /// `from` and `to`.
    Failed { detail: String, from: Duration, to: Duration },
    /// Not seen to: an error, and why.
    Unseen(String),
}

/// One case's recovery, for M3.
struct CaseRecovery {
    case: u64,
    /// From when the restoration was delivered to when lspcheck stopped watching.
    window: (Duration, Duration),
    /// Each stable probe's outcome, in the order of [`Recovery::stable`].
    outcomes: Vec<ProbeEnd>,
}

impl CaseRecovery {
    /// The windows in which output lspcheck missed may have changed outcome
    /// `i`: the recovery window, and before it, from when a deciding publish
    /// read before the restoration was read.
    fn windows(&self, i: usize) -> impl Iterator<Item = (Duration, Duration)> {
        let before = match self.outcomes[i] {
            ProbeEnd::Recovered { since: Some(at), .. } => Some((at, self.window.0)),
            _ => None,
        };
        std::iter::once(self.window).chain(before)
    }
}

/// What M3 judges: the probes with stable baselines and how each case's
/// restoration went ([design](../docs/source-mutations.md#recovery)).
#[derive(Default)]
struct Recovery {
    expect: Expect,
    /// The profile's `no_errors`, unless the server contradicted it at baseline.
    no_errors: bool,
    /// The profile's `recovery_timeout`.
    timeout: Duration,
    /// Why the server didn't settle, if it didn't.
    unsettled: Option<String>,
    stable: Vec<Stable>,
    /// Each probe without a stable baseline, and why.
    unused: Vec<String>,
    /// Pushed diagnostics are a probe whose baselines are still to be
    /// taken, just before the first mutation.
    pushes_pending: bool,
    /// Why the profile's `no_errors` and the server disagree, if they do.
    contradicted: Option<String>,
    cases: Vec<CaseRecovery>,
    pushes: PushLog,
    /// The seed documents' URIs, once pushed baselines have been taken.
    uris: Vec<String>,
    /// When lspcheck began writing the first change to each seed document,
    /// by its index, for those it changed.
    changed: Vec<Option<Duration>>,
}

impl Recovery {
    /// Takes the pushed diagnostics' baselines just before the first
    /// mutation: for each seed document, the publishes labelled with version
    /// 1 read since it was opened; if they are all equal after projection,
    /// and lspcheck missed nothing since, the last. Held only to
    /// `no_errors`, they need only agree that there is no Error, as later
    /// ones do ([`PushBaseline`]). Then holds the profile's `no_errors` to
    /// every diagnostics baseline, and to each publish taken for one.
    fn before_first_mutation(&mut self, s: &Session, docs: &[SeedDoc], until: Duration) {
        let msgs = &s.messages;
        let errors_only = self.no_errors && self.expect == Expect::Observe;
        // An Error in a publish taken for a baseline before its last.
        let mut earlier_error: Option<(String, Value)> = None;
        if std::mem::take(&mut self.pushes_pending) {
            self.uris = docs.iter().map(|doc| doc.uri.clone()).collect();
            for (d, doc) in docs.iter().enumerate() {
                let label = format!("{} of {}", profile::Probe::PublishDiagnostics.name(), doc.name);
                // A publish lspcheck missed may have differed from those it read.
                if let Some(why) = s.incomplete_within(doc.version_at, until) {
                    self.unused.push(format!(
                        "{label}: lspcheck may have missed a publishDiagnostics before the first mutation, because {why}"
                    ));
                    continue;
                }
                let publishes: Option<Vec<Value>> = msgs
                    .iter()
                    .filter(|(at, m)| *at >= doc.version_at && labelled_publish(m, docs) == Some((d, 1)))
                    .map(|(_, m)| recovery::project(profile::Probe::PublishDiagnostics, &m.value["params"]))
                    .collect();
                let Some(publishes) = publishes else {
                    self.unused.push(format!(
                        "{label}: malformed diagnostics labelled with version 1 arrived before the first mutation"
                    ));
                    continue;
                };
                match publishes.last() {
                    None => self.unused.push(format!(
                        "{label}: no publishDiagnostics labelled with version 1 arrived before the first mutation"
                    )),
                    Some(last) if !errors_only && publishes.iter().any(|p| p != last) => self.unused.push(format!(
                        "{label}: the {} publishDiagnostics labelled with version 1 before the first mutation differed",
                        publishes.len()
                    )),
                    Some(last) => {
                        if earlier_error.is_none() {
                            earlier_error = publishes
                                .iter()
                                .find_map(recovery::first_error)
                                .map(|error| (label.clone(), error.clone()));
                        }
                        self.stable.push(Stable {
                            doc: d,
                            probe: profile::Probe::PublishDiagnostics,
                            label,
                            params: None,
                            baseline: last.clone(),
                            baseline_window: Some((doc.version_at, until)),
                        })
                    }
                }
            }
        }
        let at_baseline = self
            .stable
            .iter()
            .filter(|s| is_diagnostics(s.probe))
            .find_map(|s| recovery::first_error(&s.baseline).map(|e| (s.label.clone(), e.clone(), "at baseline")));
        let earlier = earlier_error.map(|(label, error)| {
            (label, error, "in a publishDiagnostics labelled with version 1 before the first mutation")
        });
        if self.no_errors
            && let Some((label, error, when)) = at_baseline.or(earlier)
        {
            self.contradicted = Some(format!(
                "the profile and the server disagree before any mutation: mutation.recovery.no_errors says the seed \
                 has no Error diagnostics, but {label} has {} {when}",
                metamodel::shorten_value(&error)
            ));
            self.no_errors = false;
        }
    }

    /// Notes that lspcheck is about to write a change to seed document `d`, at `at`.
    fn changing(&mut self, d: usize, at: Duration) {
        if self.changed.len() <= d {
            self.changed.resize(d + 1, None);
        }
        self.changed[d].get_or_insert(at);
    }

    /// What M3 holds later publishes to, if `s` is pushed diagnostics.
    fn push_baseline(&self, s: &Stable) -> Option<PushBaseline> {
        let others = self.changed.iter().enumerate().filter(|&(d, _)| d != s.doc);
        Some(PushBaseline {
            label: s.label.clone(),
            uri: self.uris.get(s.doc)?.clone(),
            opened_at: s.baseline_window?.0,
            taken_at: s.baseline_window?.1,
            held_until: others.filter_map(|(_, at)| *at).min(),
            baseline: s.baseline.clone(),
            no_errors: self.no_errors,
            expected: self.expect == Expect::Baseline,
        })
    }

    /// Whether `projected`, an answer of stable probe `i`, shows it
    /// recovered: equal to its baseline, or, for diagnostics held only to
    /// `no_errors`, free of Error diagnostics.
    fn recovered(&self, i: usize, projected: &Value) -> bool {
        let s = &self.stable[i];
        if self.no_errors && self.expect == Expect::Observe && is_diagnostics(s.probe) {
            recovery::first_error(projected).is_none()
        } else {
            *projected == s.baseline
        }
    }

    /// Whether the profile holds probe `i` to an expectation, so that a
    /// difference lspcheck saw in full fails M3.
    fn held(&self, i: usize) -> bool {
        self.expect == Expect::Baseline || (self.no_errors && is_diagnostics(self.stable[i].probe))
    }

    /// Takes in publish `index`, of document `d` and labelled `label`, for
    /// that document's push probes, if it describes the current version.
    fn push_read(
        &self,
        watches: &mut [PushWatch],
        msgs: &[(Duration, Message)],
        docs: &[SeedDoc],
        d: usize,
        label: i64,
        index: usize,
    ) {
        let (at, m) = &msgs[index];
        if label != docs[d].version || *at < docs[d].version_at {
            return;
        }
        let projected = recovery::project(profile::Probe::PublishDiagnostics, &m.value["params"]);
        for (i, s) in self.stable.iter().enumerate() {
            if s.doc != d || s.probe != profile::Probe::PublishDiagnostics {
                continue;
            }
            let w = &mut watches[i];
            w.latest = Some((index, *at));
            let Some(projected) = &projected else {
                w.invalid = true;
                continue;
            };
            if w.matched.is_none() && self.recovered(i, projected) {
                w.matched = Some(*at);
            }
            if recovery::first_error(projected).is_some() {
                w.clean_since = None;
            } else {
                w.clean_since.get_or_insert(*at);
            }
        }
    }

    /// Whether every stable probe has been seen to recover. With `no_errors`,
    /// pushed diagnostics are read to the end of the bound: the last publish
    /// by then is the server's final word.
    fn all_seen(&self, seen: &[Option<(Duration, bool)>], watches: &[PushWatch]) -> bool {
        self.stable.iter().enumerate().all(|(i, s)| match s.params {
            Some(_) => seen[i].is_some(),
            None => watches[i].matched.is_some() && !self.no_errors,
        })
    }

    /// The outcome for probe `i` of case `k` when its deciding answer,
    /// `projected`, didn't show it recovered: a failure when the profile
    /// holds it to an expectation and lspcheck saw the answer in full
    /// (`whole`; what it may have missed in `window` is judged with M3),
    /// else an error that shows the difference.
    #[allow(clippy::too_many_arguments)]
    fn differs(
        &self,
        i: usize,
        k: u64,
        deciding: &str,
        projected: &Value,
        window: (Duration, Duration),
        whole: Result<(), String>,
        how_long: &str,
    ) -> ProbeEnd {
        let s = &self.stable[i];
        let error = (self.no_errors && is_diagnostics(s.probe)).then(|| recovery::first_error(projected)).flatten();
        let shown = match (error, recovery::difference(&s.baseline, projected)) {
            (Some(e), _) => format!(
                "{deciding} has {}, though mutation.recovery.no_errors says the seed has no Error diagnostics",
                metamodel::shorten_value(e)
            ),
            (None, Some(d)) => format!("{deciding} differs {}", d.describe(recovery::root(s.probe), "the answer")),
            (None, None) => format!("{deciding} isn't the baseline"),
        };
        let t = seconds(self.timeout);
        if !self.held(i) {
            return ProbeEnd::Unseen(format!(
                "case {k}: {} not seen to recover within {t} s; lspcheck's bound, not a protocol rule: set \
                 `[mutation.recovery].expect` if the answers are fixed ({shown})",
                s.label
            ));
        }
        if let Err(why) = whole {
            return ProbeEnd::Unseen(format!("case {k}: {}: {why}, so this isn't a failure ({shown})", s.label));
        }
        let what = if error.is_some() { "isn't free of Error diagnostics" } else { "didn't return to its baseline" };
        ProbeEnd::Failed {
            detail: format!(
                "case {k}: {} {what} within {t} s of the restoration (mutation.recovery.recovery_timeout): {shown}; \
                 {how_long}",
                s.label
            ),
            from: window.0,
            to: window.1,
        }
    }
}

/// The baseline ([design](../docs/source-mutations.md#the-scenario)): asks
/// each request probe about each seed document, then again every
/// [`BASELINE_GAP`], until two answers in a row are equal after projection,
/// within `timeout`. A probe with a stable answer is used; each other is
/// listed with why it isn't.
#[allow(clippy::too_many_arguments)]
async fn take_baseline(
    ctx: &mut Ctx<'_>,
    rec: &mut Recovery,
    caps: &Value,
    docs: &[SeedDoc],
    probes: &[profile::Probe],
    encoding: Encoding,
    asked: &mut Vec<StepRequest>,
    timeout: Duration,
) -> BatchEnd {
    /// A request probe being asked: its last answer, projected, while two in
    /// a row aren't equal, and why it isn't stable yet.
    struct Asking {
        doc: usize,
        probe: profile::Probe,
        params: Value,
        last: Option<Value>,
        stable: bool,
        why: String,
    }
    let mut asking = Vec::new();
    for (d, doc) in docs.iter().enumerate() {
        for &probe in probes.iter().filter(|p| p.is_request()) {
            match step_request(caps, doc, probe.name(), Spot { line: 0, column: 0 }, encoding, "") {
                Some(params) => asking.push(Asking {
                    doc: d,
                    probe,
                    params,
                    last: None,
                    stable: false,
                    why: "it wasn't asked before settle_timeout ended".into(),
                }),
                None => rec.unused.push(format!("{} of {}: {}", probe.name(), doc.name, unoffered(caps, probe))),
            }
        }
    }
    let timeout_per_request = ctx.cfg.request_timeout;
    let deadline = ctx.s.elapsed() + timeout;
    let mut end = BatchEnd::default();
    while asking.iter().any(|a| !a.stable) && ctx.s.elapsed() < deadline {
        let round = ctx.s.elapsed();
        let pending: Vec<usize> = (0..asking.len()).filter(|&n| !asking[n].stable).collect();
        let batch =
            pending.iter().map(|&n| Ask { method: asking[n].probe.name(), params: asking[n].params.clone() }).collect();
        let start = asked.len();
        end = send_batch(ctx, asked, batch, None, "the baseline", Some(deadline)).await;
        for (request, &n) in asked[start..].iter().zip(&pending) {
            let a = &mut asking[n];
            if request.deadline_at == deadline && !matches!(request.outcome, StepOutcome::Answered(_)) {
                a.last = None;
                a.why = "no usable answer arrived before settle_timeout ended".into();
                continue;
            }
            match probe_answer(&ctx.s, request, a.probe, timeout_per_request) {
                Ok(projected) if a.last.as_ref() == Some(&projected) => a.stable = true,
                Ok(projected) => {
                    a.last = Some(projected);
                    a.why = "its answers didn't repeat before settle_timeout ended".into();
                }
                Err(why) => {
                    a.last = None;
                    a.why = format!("it {why}");
                }
            }
        }
        if end.lost.is_some() || end.capped.is_some() || asking.iter().all(|a| a.stable) {
            break;
        }
        if !read_until(&mut ctx.s, (round + BASELINE_GAP).min(deadline), |_| false).await {
            end.lost = Some(lost_output(ctx).await);
            break;
        }
    }
    for a in asking {
        let label = format!("{} of {}", a.probe.name(), docs[a.doc].name);
        match (a.stable, a.last) {
            (true, Some(baseline)) => rec.stable.push(Stable {
                doc: a.doc,
                probe: a.probe,
                label,
                params: Some(a.params),
                baseline,
                baseline_window: None,
            }),
            _ => rec.unused.push(format!("{label}: {}", a.why)),
        }
    }
    end
}

/// Watches case `k`'s recovery once the restoration lspcheck began writing
/// at `began` is delivered ([design](../docs/source-mutations.md#recovery)):
/// polls the stable request probes, [`FIRST_POLL_GAP`] apart and doubling to
/// [`LAST_POLL_GAP`], and reads the pushed diagnostics, until each is seen
/// to satisfy the recovery comparison or `recovery_timeout` ends. Each request probe
/// not seen to then gets one terminal probe, written after that.
async fn recover(
    ctx: &mut Ctx<'_>,
    rec: &mut Recovery,
    docs: &[SeedDoc],
    asked: &mut Vec<StepRequest>,
    k: u64,
    restoration: (Duration, Duration),
) -> BatchEnd {
    let (began, restored) = restoration;
    let timeout = ctx.cfg.request_timeout;
    let bound = restored + rec.timeout;
    let n = rec.stable.len();
    // For each request probe, when it was seen to recover, and whether by
    // its terminal probe.
    let mut seen: Vec<Option<(Duration, bool)>> = vec![None; n];
    let mut invalid = vec![None; n];
    let mut watches = vec![PushWatch::default(); n];
    // What was read before the restoration began gives only each
    // document's latest word about its current version: an unmutated
    // document's, which the server needn't publish again. It doesn't show
    // the probe recovered, since a change to another seed document may
    // change its diagnostics at the same version: it decides only if it is
    // still the last publish read by the end of the bound.
    rec.pushes.scan(&ctx.s.messages, docs, began);
    for s in rec.stable.iter().filter(|s| s.params.is_none()) {
        if let Some(&index) = rec.pushes.latest[s.doc].get(&docs[s.doc].version) {
            rec.push_read(&mut watches, &ctx.s.messages, docs, s.doc, docs[s.doc].version, index);
        }
    }
    for w in &mut watches {
        w.matched = None;
    }
    let (mut polls, mut last, mut spent) = (0u32, restored, false);
    let mut end = BatchEnd::default();
    loop {
        for (d, label, index) in rec.pushes.scan(&ctx.s.messages, docs, bound) {
            rec.push_read(&mut watches, &ctx.s.messages, docs, d, label, index);
        }
        // One reading of the clock decides both whether the bound has ended
        // and whether a poll is due, so no poll is sent past either limit.
        let now = ctx.s.elapsed();
        if rec.all_seen(&seen, &watches) || now >= bound {
            break;
        }
        let pending: Vec<usize> = (0..n).filter(|&i| rec.stable[i].params.is_some() && seen[i].is_none()).collect();
        let step = if pending.is_empty() { NextPoll::Deadline } else { next_poll(polls, last, bound) };
        spent |= step == NextPoll::Spent;
        let until = match step {
            NextPoll::Due(due) => due,
            NextPoll::Deadline | NextPoll::Spent => bound,
        };
        if now < until {
            let alive = read_until(&mut ctx.s, until, |s| {
                for (d, label, index) in rec.pushes.scan(&s.messages, docs, bound) {
                    rec.push_read(&mut watches, &s.messages, docs, d, label, index);
                }
                rec.all_seen(&seen, &watches)
            })
            .await;
            if !alive {
                end.lost = Some(lost_output(ctx).await);
                break;
            }
            continue;
        }
        polls += 1;
        let batch = pending
            .iter()
            .map(|&i| Ask {
                method: rec.stable[i].probe.name(),
                params: rec.stable[i].params.clone().expect("a request probe"),
            })
            .collect();
        let start = asked.len();
        end = send_batch(ctx, asked, batch, Some(k), &format!("recovery poll {polls} of case {k}"), None).await;
        for (request, &i) in asked[start..].iter().zip(&pending) {
            match probe_answer(&ctx.s, request, rec.stable[i].probe, timeout) {
                Ok(projected) if rec.recovered(i, &projected) => {
                    let at = ctx.s.answered_at(&request.id).unwrap_or(request.deadline_at);
                    seen[i] = Some((at.saturating_sub(restored), false));
                }
                Err(why)
                    if matches!(ctx.s.answer_to(&request.id).map(|m| &m.kind),
                    Some(Kind::Response { outcome: Outcome::Result(result), .. })
                        if recovery::project(rec.stable[i].probe, result).is_none()) =>
                {
                    invalid[i] = Some(why);
                }
                _ => {}
            }
        }
        if end.lost.is_some() || end.capped.is_some() {
            break;
        }
        last = ctx.s.elapsed();
    }
    // Everything read by the end of the bound, for the pushed diagnostics.
    let drained = batch_stopped(&end).is_none() && ctx.s.absorb_all().await;
    refresh_recovery_stop(ctx, &mut end, &format!("the recovery drain of case {k}")).await;
    let stopped = batch_stopped(&end);
    for (d, label, index) in rec.pushes.scan(&ctx.s.messages, docs, bound) {
        rec.push_read(&mut watches, &ctx.s.messages, docs, d, label, index);
    }
    // The terminal probes: requests written after the bound, whose answers decide.
    let mut terminal: Vec<Option<usize>> = vec![None; n];
    let watched = ctx.s.elapsed();
    if stopped.is_none() {
        let pending: Vec<usize> = (0..n).filter(|&i| rec.stable[i].params.is_some() && seen[i].is_none()).collect();
        if !pending.is_empty() {
            let batch = pending
                .iter()
                .map(|&i| Ask {
                    method: rec.stable[i].probe.name(),
                    params: rec.stable[i].params.clone().expect("a request probe"),
                })
                .collect();
            let start = asked.len();
            end = send_batch(ctx, asked, batch, Some(k), &format!("the terminal probes of case {k}"), None).await;
            for (offset, &i) in pending.iter().enumerate().filter(|(offset, _)| start + offset < asked.len()) {
                terminal[i] = Some(start + offset);
            }
        }
    }
    refresh_recovery_stop(ctx, &mut end, &format!("the terminal probes of case {k}")).await;
    // A stop during the terminal probes leaves the case unjudged: what the
    // server would have said next is unknown, so no difference fails it.
    let interrupted = match (&stopped, batch_stopped(&end)) {
        (None, Some(why)) => Err(format!("{why} during the terminal probes of case {k}")),
        _ => Ok(()),
    };
    let unwritten = batch_stopped(&end).unwrap_or_else(|| "lspcheck stopped".into());
    let t = seconds(rec.timeout);
    let polled = format!(
        "lspcheck polled {polls} time(s) in the {} s before it sent the terminal probe",
        seconds_3(watched.saturating_sub(restored))
    );
    let mut outcomes = Vec::with_capacity(n);
    for i in 0..n {
        let s = &rec.stable[i];
        let outcome = if let Some(why) = &invalid[i] {
            ProbeEnd::Unseen(format!("case {k}: {} {why}", s.label))
        } else if watches[i].invalid {
            ProbeEnd::Unseen(format!("case {k}: {} had malformed diagnostics during recovery", s.label))
        } else if s.params.is_some() {
            match (seen[i], &stopped, terminal[i]) {
                (Some((after, terminal)), ..) => ProbeEnd::Recovered { after, terminal, since: None },
                (None, Some(why), _) => {
                    ProbeEnd::Unseen(format!("case {k}: {} wasn't seen to recover: {why}", s.label))
                }
                (None, None, None) => ProbeEnd::Unseen(format!(
                    "case {k}: {} wasn't seen to recover, and its terminal probe wasn't written: {unwritten}",
                    s.label
                )),
                (None, None, Some(index)) => {
                    let request = &asked[index];
                    match probe_answer(&ctx.s, request, s.probe, timeout) {
                        Ok(projected) if rec.recovered(i, &projected) => {
                            let at = ctx.s.answered_at(&request.id).unwrap_or(request.deadline_at);
                            ProbeEnd::Recovered { after: at.saturating_sub(restored), terminal: true, since: None }
                        }
                        Ok(projected) => {
                            let to = ctx.s.answered_at(&request.id).unwrap_or(request.deadline_at);
                            let whole = if spent {
                                Err(format!(
                                    "lspcheck stopped polling at its budget of {MAX_POLLS} polls before \
                                     recovery_timeout ended"
                                ))
                            } else {
                                interrupted.clone()
                            };
                            rec.differs(
                                i,
                                k,
                                "its terminal probe's answer",
                                &projected,
                                (request.at, to),
                                whole,
                                &polled,
                            )
                        }
                        Err(why) => ProbeEnd::Unseen(format!(
                            "case {k}: {} wasn't seen to recover within {t} s, and its terminal probe {why}",
                            s.label
                        )),
                    }
                }
            }
        } else {
            let w = &watches[i];
            let version = docs[s.doc].version;
            match (w.matched, &stopped, w.latest) {
                (Some(at), ..) if !rec.no_errors => {
                    ProbeEnd::Recovered { after: at.saturating_sub(restored), terminal: false, since: None }
                }
                (_, Some(why), _) => ProbeEnd::Unseen(format!("case {k}: {} wasn't seen to recover: {why}", s.label)),
                _ if !drained => ProbeEnd::Unseen(format!(
                    "case {k}: {}: lspcheck couldn't finish reading what the server sent within recovery_timeout",
                    s.label
                )),
                (_, None, None) => ProbeEnd::Unseen(format!(
                    "case {k}: {}: no publishDiagnostics labelled with version {version} was read within {t} s of \
                     the restoration, and LSP doesn't require one for every version",
                    s.label
                )),
                (matched, None, Some((index, at))) => {
                    let params = &ctx.s.messages[index].1.value["params"];
                    let projected =
                        recovery::project(profile::Probe::PublishDiagnostics, params).expect("a publish projects");
                    let deciding = format!(
                        "the last publishDiagnostics labelled with version {version} read within {t} s of the \
                         restoration"
                    );
                    let error = rec.no_errors && recovery::first_error(&projected).is_some();
                    let read = format!("lspcheck read all the server sent in those {t} s, and polled {polls} time(s)");
                    let since = (at < restored).then_some(at);
                    match (error, matched) {
                        (false, _) if rec.no_errors && rec.expect == Expect::Observe => ProbeEnd::Recovered {
                            after: w.clean_since.unwrap_or(at).saturating_sub(restored),
                            terminal: false,
                            since,
                        },
                        (false, Some(m)) => {
                            ProbeEnd::Recovered { after: m.saturating_sub(restored), terminal: false, since }
                        }
                        (false, None) if rec.recovered(i, &projected) => {
                            ProbeEnd::Recovered { after: at.saturating_sub(restored), terminal: false, since }
                        }
                        _ => {
                            let whole = interrupted.clone().and_then(|()| match version {
                                1 => Err(format!(
                                    "{deciding} describes the opened text but was read after lspcheck began changing \
                                     another seed document, so it may be version 1's analysis finishing late or \
                                     diagnostics that depend on that document"
                                )),
                                _ => Ok(()),
                            });
                            rec.differs(i, k, &deciding, &projected, (at, bound), whole, &read)
                        }
                    }
                }
            }
        };
        outcomes.push(outcome);
    }
    rec.cases.push(CaseRecovery { case: k, window: (restored, ctx.s.elapsed()), outcomes });
    end
}

async fn refresh_recovery_stop(ctx: &mut Ctx<'_>, end: &mut BatchEnd, place: &str) {
    if end.lost.is_none() && (ctx.s.stdout_closed() || !ctx.s.is_alive() || ctx.s.stopped_reading().is_some()) {
        end.lost = Some(lost_output(ctx).await);
    }
    if end.capped.is_none() {
        end.capped = answers_capped(&ctx.s, 0, place);
    }
}

/// Why a batch stopped the case it was part of, if it did.
fn batch_stopped(end: &BatchEnd) -> Option<String> {
    match (&end.lost, &end.capped) {
        (Some(Lost::Gone(why) | Lost::Uninspected(why) | Lost::Undelivered(why) | Lost::AfterWithheld(why)), _)
        | (None, Some(why)) => Some(why.clone()),
        (None, None) => None,
    }
}

/// A duration in seconds, to the millisecond.
fn seconds_3(d: Duration) -> String {
    format!("{:.3}", d.as_secs_f64())
}

/// The params of a step's request: K1's, at `spot`, about the document as
/// it now is; `workspace/symbol` asks for `query`. `None` when K1 wouldn't
/// send the method about this document.
fn step_request(
    caps: &Value,
    doc: &SeedDoc,
    method: &str,
    spot: Spot,
    encoding: Encoding,
    query: &str,
) -> Option<Value> {
    let d = capabilities::Document { uri: &doc.uri, language_id: &doc.language_id, text: &doc.current, opened: true };
    let (requests, _) = capabilities::requests(caps, &d, &[spot], encoding);
    let mut params = requests.into_iter().find(|r| r.method == method)?.params;
    if method == "workspace/symbol" {
        params["query"] = query.into();
    }
    Some(params)
}

/// How a case's mutations are named in M1's detail.
fn describe_edits(step: &mutation::Step) -> String {
    let edits: Vec<String> = step.mutations.iter().map(|m| format!("{} at {}", m.operator.name(), m.offset)).collect();
    edits.join(", ")
}

/// The mutation scenario ([design](../docs/source-mutations.md#the-scenario)):
/// open the seed documents, let the server settle and take the recovery
/// probes' baselines, run seeded cases that mutate them step by step and
/// ask about each mutated text, restore the clean text after each case and
/// watch the answers return, then shut down. M1 judges whether the server
/// survives, M2 whether every request is answered, M3 whether it recovers.
async fn mutation_scenario(ctx: &mut Ctx<'_>) {
    let settings = ctx.cfg.mutation.clone().expect("the mutation scenario runs only with --mutate");
    let seed = settings.seed.expect("main chooses the seed");
    let mut summary = MutationSummary {
        seed,
        format: mutation::FORMAT,
        cases: settings.cases,
        cases_run: 0,
        stopped: None,
        ..MutationSummary::default()
    };
    let isolate = ctx.isolate.clone();
    let trial = isolate.as_ref().and_then(|i| i.trial.as_deref());
    if let Some(i) = &isolate {
        ctx.s.note(format!("this session runs case {} of the mutation run alone, from seed {seed}", i.start.case));
    }
    let all = |ctx: &mut Ctx<'_>, verdict: Verdict, detail: String| {
        for id in ["M1", "M2", "M3"] {
            ctx.report(id, verdict, detail.clone());
        }
    };
    let params = ctx.with_profile(capabilities_initialize_params(&ctx.root));
    let id = ctx.s.fresh_id();
    let startup_bytes = mutation_startup_bytes(&id, &params, ctx.cfg.configuration.as_ref());
    if startup_bytes > MUTATION_BYTES {
        let why = format!(
            "the profile's initializationOptions and settings would write {startup_bytes} bytes before any mutation, past the scenario's cap of 64 MiB"
        );
        all(ctx, Verdict::Error, why.clone());
        summary.stopped = Some(why);
        ctx.mutation = Some(summary);
        return;
    }
    // Until the startup messages are written, answers may use only what they
    // and shutdown leave.
    ctx.s.cap_answers(MUTATION_BYTES, startup_bytes);
    let reply = match ctx.initialize_prepared(&id, params).await {
        Ok(reply) => reply,
        Err(InitFailure::Violation(why) | InitFailure::Absent(why) | InitFailure::Blocked(why)) => {
            let why = match answers_capped(&ctx.s, 0, "the reply to initialize") {
                Some(capped) => format!("{capped}; then initialize didn't succeed: {why}"),
                None => format!("initialize didn't succeed: {why}"),
            };
            all(ctx, Verdict::Error, why.clone());
            summary.stopped = Some(why);
            ctx.mutation = Some(summary);
            return;
        }
    };
    ctx.s.cap_answers(MUTATION_BYTES, SHUTDOWN_RESERVE);
    let Some(caps) = initialize_capabilities(&reply).filter(|c| c.is_object()).cloned() else {
        let why = "initialize had no capabilities object (see L2)".to_string();
        all(ctx, Verdict::Error, why.clone());
        summary.stopped = Some(why);
        ctx.mutation = Some(summary);
        leave(ctx).await;
        return;
    };
    let sync = match documents::sync_kind(&json!({"capabilities": caps})) {
        SyncKind::Full => mutation::Sync::Full,
        SyncKind::Incremental => mutation::Sync::Incremental,
        SyncKind::None => {
            let why = "the server takes no document changes (textDocumentSync change is absent or 0)".to_string();
            all(ctx, Verdict::Skip, why.clone());
            summary.stopped = Some(why);
            ctx.mutation = Some(summary);
            leave(ctx).await;
            return;
        }
    };
    if !opens_documents(&reply) {
        let why = "the server doesn't ask for didOpen (textDocumentSync openClose)".to_string();
        all(ctx, Verdict::Skip, why.clone());
        summary.stopped = Some(why);
        ctx.mutation = Some(summary);
        leave(ctx).await;
        return;
    }
    let encoding = match negotiated_encoding(&reply, &ctx.offered) {
        Ok(encoding) => encoding,
        Err(why) => {
            all(ctx, Verdict::Error, why.clone());
            summary.stopped = Some(why);
            ctx.mutation = Some(summary);
            leave(ctx).await;
            return;
        }
    };
    // The seed texts as the server finds them on disk: the fixture may have
    // changed since the profile was read.
    let mut docs = Vec::new();
    for seed_file in &settings.seeds {
        let path: PathBuf =
            std::iter::once(ctx.root.as_os_str()).chain(seed_file.path.split('/').map(std::ffi::OsStr::new)).collect();
        let text = match std::fs::read(&path).map(String::from_utf8) {
            Ok(Ok(text)) if text.len() <= settings.planner.max_document_bytes => Ok(text),
            Ok(Ok(_)) => Err(format!("{} in the workspace grew past mutation.max_document_kib", seed_file.path)),
            Ok(Err(_)) => Err(format!("{} in the workspace isn't UTF-8 text", seed_file.path)),
            Err(e) => Err(format!("couldn't read {} in the workspace: {e}", seed_file.path)),
        };
        let text = match text {
            Ok(text) => text,
            Err(why) => {
                all(ctx, Verdict::Error, why.clone());
                summary.stopped = Some(why);
                ctx.mutation = Some(summary);
                leave(ctx).await;
                return;
            }
        };
        docs.push(SeedDoc {
            name: seed_file.path.clone(),
            uri: file_uri(&path),
            language_id: seed_file.language_id.clone(),
            current: text.clone(),
            clean: text,
            version: 1,
            version_at: Duration::ZERO,
        });
    }
    if let Some(why) = answers_capped(&ctx.s, 0, "the seed files were opened") {
        all(ctx, Verdict::Error, why.clone());
        summary.stopped = Some(why);
        ctx.mutation = Some(summary);
        leave(ctx).await;
        return;
    }
    let openings: Vec<Value> = docs
        .iter()
        .map(|doc| {
            json!({"textDocument": {
                "uri": doc.uri, "languageId": doc.language_id, "version": 1, "text": doc.clean
            }})
        })
        .collect();
    let mut ext = Extended::new(encoding, docs.iter().map(|d| d.uri.clone()));
    ext.withdrawable = ctx.withdrawable.clone();
    let opening_bytes = ctx.s.bytes_written()
        + SHUTDOWN_RESERVE
        + openings.iter().map(|params| notification_bytes("textDocument/didOpen", params)).sum::<u64>();
    if opening_bytes > MUTATION_BYTES {
        let why =
            format!("opening the seed files would write {opening_bytes} bytes, past the scenario's cap of 64 MiB");
        all(ctx, Verdict::Error, why.clone());
        summary.stopped = Some(why);
        ctx.mutation = Some(summary);
        leave(ctx).await;
        return;
    }
    for (d, params) in openings.into_iter().enumerate() {
        let at = ctx.s.elapsed();
        ext.record(&ctx.s, &[], d, at, 1, docs[d].clean.clone());
        docs[d].version_at = at;
        if let Err(e) = ctx.s.notify("textDocument/didOpen", Some(params)).await {
            let why = match lost_after_write(ctx, &format!("didOpen for {}", docs[d].name), &e).await {
                Lost::Gone(why) | Lost::Uninspected(why) | Lost::Undelivered(why) | Lost::AfterWithheld(why) => why,
            };
            let why = format!("before the first mutation: {why}");
            all(ctx, Verdict::Error, why.clone());
            summary.stopped = Some(why);
            ctx.mutation = Some(summary);
            leave_extended(ctx, &mut ext, &[]).await;
            return;
        }
    }
    // The methods a step asks, in K1's order, as the profile allows.
    let methods: Vec<&'static str> = {
        let d = capabilities::Document {
            uri: &docs[0].uri,
            language_id: &docs[0].language_id,
            text: &docs[0].clean,
            opened: true,
        };
        let (requests, _) = capabilities::requests(&caps, &d, &[Spot { line: 0, column: 0 }], encoding);
        let mut methods: Vec<&'static str> = Vec::new();
        for r in requests {
            let allowed = settings.requests.as_ref().is_none_or(|allowed| allowed.contains(&r.method));
            if allowed && !methods.contains(&r.method) {
                methods.push(r.method);
            }
        }
        methods
    };
    if ctx.cfg.minimize {
        summary.trace.setup(&docs, &settings, encoding, sync, &methods);
    }
    let timeout = ctx.cfg.request_timeout;
    let case_budget = settings.case_budget(timeout);
    // The request round robin runs across cases; an isolated case starts
    // where it started in the main run.
    let mut cursor = isolate.as_ref().map_or(0, |i| i.start.cursor);
    let mut asked: Vec<StepRequest> = Vec::new();
    let mut versions = 0u64;
    let mut lost: Option<(Lost, String)> = None;
    let mut cut_short = 0u64;
    // Settle, then the baseline, before the first case; each within
    // settle_timeout. The run's own budget starts after them.
    let settle_timeout = settings.settle_timeout(ctx.cfg.startup_timeout);
    let probes = settings.recovery.probes.clone().unwrap_or_else(|| profile::Probe::ALL.to_vec());
    let mut rec = Recovery {
        expect: settings.recovery.expect,
        no_errors: settings.recovery.no_errors,
        timeout: settings.recovery_timeout(timeout),
        pushes_pending: probes.contains(&profile::Probe::PublishDiagnostics),
        ..Recovery::default()
    };
    rec.unsettled = settle_server(&mut ctx.s, settle_timeout).await;
    if let Some(why) = &rec.unsettled {
        ctx.s.note(why.clone());
    }
    let baseline = take_baseline(ctx, &mut rec, &caps, &docs, &probes, encoding, &mut asked, settle_timeout).await;
    if let Some(how) = baseline.lost {
        lost = Some((how, "the baseline".into()));
    }
    // Why the written-bytes cap stopped the run, if it did.
    let mut capped = baseline.capped;
    // What the case reserve keeps for recovery: the most polls and the
    // terminal probes, each asking every stable request probe.
    let probe_bytes: u64 = rec
        .stable
        .iter()
        .filter(|s| s.params.is_some())
        .map(|s| REQUEST_RESERVE + 2 * docs[s.doc].uri.len() as u64)
        .sum();
    let recovery_reserve = (MAX_POLLS as u64 + 1) * probe_bytes;
    // An isolated case keeps the main run's deadline.
    let run_deadline = isolate.as_ref().map_or_else(|| Instant::now() + settings.run_timeout, |i| i.run_deadline);
    summary.run_deadline = Some(run_deadline);
    let cases = match &isolate {
        Some(i) => i.start.case..i.start.case + 1,
        None => 0..settings.cases,
    };
    // The case under way when the server was lost, if it was.
    let lost_before = lost.is_some();
    let mut last_case = None;
    'cases: for k in cases {
        if lost.is_some() || capped.is_some() {
            break;
        }
        last_case = Some(k);
        if let Some(why) = answers_capped(&ctx.s, 0, &format!("case {k}")) {
            capped = Some(why);
            break;
        }
        let admitted = Instant::now();
        let Some(case_deadline) = mutation_case_deadline(admitted, run_deadline, case_budget) else {
            summary.stopped = Some(format!(
                "mutation.run_timeout ({} s) left less than a case's budget ({} s) for case {k}",
                seconds(settings.run_timeout),
                seconds(case_budget)
            ));
            break;
        };
        let clean: Vec<String> = docs.iter().map(|d| d.clean.clone()).collect();
        let plan = if let Some(trial) = trial {
            // Never apply rebased byte offsets to a different workspace.
            if !summary.trace.compatible(&trial.setup) {
                summary.stopped = Some("the seed files or server capabilities changed".into());
                break;
            }
            trial.case.clone()
        } else {
            mutation::plan_case(seed, k, &clean, &settings.planner)
        };
        let start = CaseStart { case: k, cursor, versions: docs.iter().map(|d| d.version).collect() };
        // Alone, the case sends the versions it sent in the main run: LSP
        // versions need only increase, and its didChange notifications are
        // then the main run's, byte for byte. A document the case doesn't
        // change keeps the version the server has.
        if let Some(i) = &isolate {
            for step in &plan.steps {
                docs[step.document].version = i.start.versions[step.document];
            }
        }
        // Every change of the case, worked out before any is sent: their
        // exact sizes go into the byte reserve, and lspcheck's own
        // arithmetic is checked before the server sees any of it.
        let mut texts = clean.clone();
        let mut next_version: Vec<i64> = docs.iter().map(|d| d.version).collect();
        let mut steps = Vec::new();
        let mut reserve = SHUTDOWN_RESERVE + recovery_reserve;
        for step in &plan.steps {
            let d = step.document;
            let (changes, after) = match mutation::step_changes(&texts[d], step, encoding, sync) {
                Ok(changed) => changed,
                Err(e) => {
                    all(ctx, Verdict::Error, format!("case {k}: {e}"));
                    summary.stopped = Some(format!("case {k}: {e}"));
                    ctx.mutation = Some(summary);
                    restore_and_leave(ctx, &mut docs, sync, &mut ext, &asked).await;
                    return;
                }
            };
            next_version[d] += 1;
            let params = did_change(&docs[d].uri, next_version[d], &changes);
            let change_bytes = notification_bytes("textDocument/didChange", &params);
            reserve += change_bytes;
            reserve += settings.requests_per_step as u64 * (REQUEST_RESERVE + 2 * docs[d].uri.len() as u64);
            texts[d] = after.clone();
            steps.push((step, params, change_bytes, after, next_version[d]));
        }
        let restoring = match restoration_reserve(
            &docs,
            steps.iter().map(|(step, _, _, after, version)| (step.document, after.as_str(), *version)),
            encoding,
            sync,
        ) {
            Ok(bytes) => bytes,
            Err(e) => {
                all(ctx, Verdict::Error, format!("case {k}: {e}"));
                summary.stopped = Some(format!("case {k}: {e}"));
                ctx.mutation = Some(summary);
                restore_and_leave(ctx, &mut docs, sync, &mut ext, &asked).await;
                return;
            }
        };
        reserve += restoring;
        if ctx.s.bytes_written() + reserve > MUTATION_BYTES {
            summary.stopped = Some(format!(
                "case {k} could write up to {reserve} bytes, past the scenario's cap of {} MiB with {} written",
                MUTATION_BYTES / (1024 * 1024),
                ctx.s.bytes_written()
            ));
            break;
        }
        // The case's own writes fit, as reserved; answers may use only what
        // its restoration and shutdown leave, and each step checks it still
        // fits beside them.
        ctx.s.cap_answers(MUTATION_BYTES, restoring + SHUTDOWN_RESERVE);
        let record: Vec<Value> = steps
            .iter()
            .map(|(step, _, _, _, version)| {
                json!({
                    "document": docs[step.document].name,
                    "version": version,
                    "edits": step.mutations.iter().map(mutation::record).collect::<Vec<_>>(),
                })
            })
            .collect();
        let mut metadata = json!({"format": mutation::FORMAT, "seed": seed, "case": k, "steps": record});
        if let Some(trial) = trial {
            metadata["original_steps"] = json!(trial.batches.iter().map(|b| b.step + 1).collect::<Vec<_>>());
        }
        ctx.s.record_mutation(metadata);
        if ctx.cfg.minimize && isolate.is_some() && trial.is_none() {
            summary.trace.begin(&plan);
        }
        summary.cases_run += 1;
        summary.starts.push(start);
        ext.cases.push((ctx.s.elapsed(), k));
        summary.case_times.push((ctx.s.elapsed(), k));
        let mut restoring = None;
        let mut rng = mutation::SplitMix64::stream(seed, k, "requests");
        for (j, (step, params, change_bytes, after, version)) in steps.iter().enumerate() {
            if Instant::now() >= case_deadline {
                cut_short += 1;
                break;
            }
            let d = step.document;
            let original = trial.map_or(j, |p| p.batches[j].step);
            let place = format!("case {k}, step {} ({})", original + 1, describe_edits(step));
            if let Some(why) = answers_capped(&ctx.s, 0, &place) {
                capped = Some(why);
                break;
            }
            if summary.first_change.is_none() && (ctx.s.output_closed().await || !ctx.s.is_alive()) {
                lost = Some((lost_output(ctx).await, place));
                break 'cases;
            }
            if Instant::now() >= case_deadline {
                cut_short += 1;
                break;
            }
            if let Some(why) = answers_capped(&ctx.s, *change_bytes, &format!("the didChange of {place}")) {
                capped = Some(why);
                break;
            }
            let change_at = ctx.s.elapsed();
            if summary.first_change.is_none() {
                rec.before_first_mutation(&ctx.s, &docs, change_at);
            }
            rec.changing(d, change_at);
            ext.record(&ctx.s, &asked, d, change_at, *version, after.clone());
            if let Err(e) = ctx.s.notify("textDocument/didChange", Some(params.clone())).await {
                lost = Some((lost_after_write(ctx, "a didChange", &e).await, place));
                break 'cases;
            }
            summary.first_change.get_or_insert(change_at);
            docs[d].current = after.clone();
            docs[d].version = *version;
            docs[d].version_at = change_at;
            versions += 1;
            restoring = docs.iter().all(|doc| doc.current == doc.clean).then(|| (change_at, ctx.s.elapsed()));
            // The step's requests, written back to back, then each waited
            // for until its own deadline.
            let mut batch = Vec::new();
            let mut requests = Vec::new();
            if let Some(trial) = trial {
                for r in &trial.batches[j].requests {
                    let Some(params) = step_request(
                        &caps,
                        &docs[d],
                        r.method,
                        r.spot.unwrap_or(Spot { line: 0, column: 0 }),
                        encoding,
                        &r.query,
                    ) else {
                        summary.trace.incomplete = true;
                        break;
                    };
                    batch.push(Ask { method: r.method, params });
                    requests.push(r.clone());
                }
            } else {
                let identifiers = mutation::identifiers(&docs[d].current, &settings.planner.lexicon);
                for slot in 0..settings.requests_per_step {
                    if methods.is_empty() {
                        break;
                    }
                    let method = methods[cursor % methods.len()];
                    cursor += 1;
                    let (line, column) = mutation::request_spot(&mut rng, &docs[d].current, &identifiers);
                    let query = mutation::request_query(&mut rng, &docs[d].current, &identifiers);
                    let spot = Spot { line, column };
                    if let Some(params) = step_request(&caps, &docs[d], method, spot, encoding, &query) {
                        if ctx.cfg.minimize {
                            // The planner draws a spot even for whole-document
                            // and workspace requests. Only move positions we sent.
                            let spot =
                                (params.get("position").is_some() || params.get("positions").is_some()).then_some(spot);
                            requests.push(minimize::Request { slot, method, spot, query });
                        }
                        batch.push(Ask { method, params });
                    }
                }
            }
            let before = asked.len();
            let end = send_batch(ctx, &mut asked, batch, Some(k), &place, None).await;
            if ctx.cfg.minimize {
                summary.trace.batch(k, original, requests, &asked[before..before + end.written], end.exit);
            }
            capped = capped.or(end.capped);
            if let Some(how) = end.lost {
                lost = Some((how, place));
                break 'cases;
            }
            capped = capped.or_else(|| answers_capped(&ctx.s, 0, &format!("the end of {place}")));
            if capped.is_some() {
                break;
            }
        }
        // The restoration is always sent, even when the case's budget ran out.
        for (d, doc) in docs.iter_mut().enumerate() {
            if doc.current == doc.clean {
                continue;
            }
            let change = match mutation::restore_change(&doc.current, &doc.clean, encoding, sync) {
                Ok(change) => change,
                Err(e) => {
                    all(ctx, Verdict::Error, format!("restoring case {k}: {e}"));
                    summary.stopped = Some(format!("restoring case {k}: {e}"));
                    ctx.mutation = Some(summary);
                    leave_extended(ctx, &mut ext, &asked).await;
                    return;
                }
            };
            let version = doc.version + 1;
            let params = did_change(&doc.uri, version, &[change]);
            let at = ctx.s.elapsed();
            restoring.get_or_insert((at, at));
            ext.record(&ctx.s, &asked, d, at, version, doc.clean.clone());
            if let Err(e) = ctx.s.notify("textDocument/didChange", Some(params)).await {
                let place = format!("restoring {} after case {k}", doc.name);
                lost = Some((lost_after_write(ctx, "the restoring didChange", &e).await, place));
                break 'cases;
            }
            restoring.as_mut().expect("restoration started").1 = ctx.s.elapsed();
            doc.current = doc.clean.clone();
            doc.version = version;
            doc.version_at = at;
            versions += 1;
        }
        ctx.s.cap_answers(MUTATION_BYTES, SHUTDOWN_RESERVE);
        // An exit or the end of output between cases is still M1's.
        if ctx.s.output_closed().await || !ctx.s.is_alive() {
            lost = Some((lost_output(ctx).await, format!("after case {k}")));
            break;
        }
        capped = capped.or_else(|| answers_capped(&ctx.s, 0, &format!("the end of case {k}")));
        if capped.is_some() {
            break;
        }
        if let Some((began, restored)) = restoring
            && !rec.stable.is_empty()
        {
            let end = recover(ctx, &mut rec, &docs, &mut asked, k, (began, restored)).await;
            if let Some(how) = end.lost {
                lost = Some((how, format!("the recovery of case {k}")));
                break;
            }
            if let Some(why) = end.capped {
                capped = Some(why);
                break;
            }
        }
    }
    if cut_short > 0 {
        summary.trace.incomplete = true;
        ctx.s.note(format!("{cut_short} case(s) ran out of their budget before their last step"));
    }
    let lost_in = last_case.zip(lost.as_ref()).filter(|_| !lost_before).map(|(case, (_, place))| (case, place.clone()));
    leave_mutation(ctx, summary, versions, lost, &asked, capped.as_deref(), &mut ext, &rec).await;
    // M1's trouble is the case during which the server was lost, with M1's
    // result, settled as M1 is.
    if let Some((case, place)) = lost_in
        && let Some(r) = ctx.results.iter().find(|r| r.id == "M1")
        && matches!(r.verdict, Verdict::Fail | Verdict::Error)
        && let Some(m) = &mut ctx.mutation
    {
        m.troubles.push(Trouble { case, what: place, result: r.clone(), unanswered: Vec::new() });
    }
}

/// Judges M1 to M3 and shuts the server down. `capped` says why the
/// written-bytes cap stopped the run before its cases were done, if it did.
// Each argument is a separate part of the scenario's end state, which the
// unit tests below set up one at a time.
#[allow(clippy::too_many_arguments)]
async fn leave_mutation(
    ctx: &mut Ctx<'_>,
    mut summary: MutationSummary,
    versions: u64,
    mut lost: Option<(Lost, String)>,
    asked: &[StepRequest],
    capped: Option<&str>,
    ext: &mut Extended,
    rec: &Recovery,
) {
    // A loss seen while a case was under way left its recovery unjudged.
    let interrupted = lost.as_ref().map(|(how, place)| match how {
        Lost::Gone(why) | Lost::Uninspected(why) | Lost::Undelivered(why) | Lost::AfterWithheld(why) => {
            format!("{why} during {place}")
        }
    });
    // Everything already read is taken in before M1 is judged: an end of
    // output queued behind it would otherwise go unseen.
    let drained = ctx.s.absorb_all().await;
    // lspcheck begins shutting down here: the server's messages are counted
    // up to now.
    summary.shutdown_at = Some(ctx.s.elapsed());
    let id = ctx.s.fresh_id();
    let deadline = Instant::now() + ctx.cfg.request_timeout;
    let registered = ctx.s.begin_request(&id, "shutdown", deadline).await;
    let exited = !ctx.s.is_alive();
    if ctx.s.stdout_closed() || exited || ctx.s.stopped_reading().is_some() {
        let seen = lost.take();
        let place = seen.as_ref().map_or_else(|| "the cases and their restorations".into(), |(_, p)| p.clone());
        lost = match (seen, lost_output(ctx).await) {
            // A loss seen before an answer was withheld stays M1's.
            (Some((Lost::Gone(why), _)), Lost::AfterWithheld(_)) => Some((Lost::Gone(why), place)),
            (_, how) => Some((how, place)),
        };
    } else if (!drained || registered.is_err()) && !matches!(lost, Some((Lost::Gone(_), _))) {
        // What lspcheck couldn't read may hold the end of output: neither a
        // pass nor a failure.
        let place = lost.map(|(_, place)| place).unwrap_or_else(|| "the cases and their restorations".into());
        let why = "lspcheck couldn't finish reading what the server had sent before shutdown".to_string();
        lost = Some((Lost::Uninspected(why), place));
    }
    if let Some((Lost::Gone(why) | Lost::Uninspected(why) | Lost::Undelivered(why) | Lost::AfterWithheld(why), place)) =
        &lost
    {
        summary.stopped = Some(format!("{why} during {place}"));
    }
    // An answer withheld up to here falls inside M1's window (which ends
    // before shutdown), so neither M1 nor M2 can pass.
    let capped = capped.map(str::to_owned).or_else(|| answers_capped(&ctx.s, 0, "judging the mutation run"));
    if let Some(why) = &capped {
        ctx.s.note(why.clone());
        summary.stopped = Some(match summary.stopped {
            Some(stopped) => format!("{stopped}; {why}"),
            None => why.clone(),
        });
    }
    judge_m1(ctx, &summary, versions, lost, capped.is_some());
    // M2's troubles: each case's requests left unanswered, or that lspcheck
    // couldn't deliver or inspect. One pending when the server went is M1's.
    // As for M2's verdict, a case's failure carries each of its unanswered
    // requests' waits, and is an error if lspcheck may have missed a reply
    // in every one. Settling names the methods left unanswered.
    let failed = |case: u64| move |t: &Trouble| t.case == case && t.check() == "M2" && t.verdict() == Verdict::Fail;
    for r in asked {
        let Some(case) = r.case else { continue };
        match r.outcome {
            StepOutcome::Unanswered => {
                let t = match summary.troubles.iter().position(failed(case)) {
                    Some(i) => &mut summary.troubles[i],
                    None => {
                        summary.troubles.push(Trouble::new(case, "M2", Verdict::Fail, r.method));
                        summary.troubles.last_mut().expect("just pushed")
                    }
                };
                t.result.absent_at.push((r.at, r.deadline_at));
                t.unanswered.push((r.method, r.at, r.deadline_at));
            }
            StepOutcome::Undelivered(_) | StepOutcome::Uninspected(_) => {
                summary.troubles.push(Trouble::new(case, "M2", Verdict::Error, r.method));
            }
            StepOutcome::Answered(_) | StepOutcome::Gone => {}
        }
    }
    ctx.mutation = Some(summary);
    judge_m2(ctx, asked, capped.as_deref());
    judge_m3(ctx, rec, interrupted.as_deref(), capped.as_deref());
    // Every case is judged by now; an answer withheld while shutting down
    // stops nothing, and the session notes it in the transcript. As in
    // `leave`, the extended checks take what was read by the time lspcheck
    // stopped waiting for shutdown's reply.
    let mut end = ctx.s.elapsed();
    if registered.is_ok() {
        let bytes = frame(&message::request(&id, "shutdown", None));
        if ctx.s.write_split(&bytes, &[], Duration::ZERO, deadline).await.is_err() {
            end = ctx.s.elapsed();
            ctx.s.abort_request(&id);
        } else {
            let answered = ctx.s.wait_response(&id, deadline).await.is_ok();
            end = ctx.s.elapsed();
            if answered && ctx.s.notify("exit", None).await.is_ok() {
                let _ = ctx.s.serve_until_exit(Instant::now() + ctx.cfg.exit_timeout).await;
            }
        }
    }
    ctx.s.take_in();
    judge_extended(ctx, ext, asked, end);
}

/// Sends each mutated document's clean text back, then leaves. For a run
/// that stops before its cases are done.
async fn restore_and_leave(
    ctx: &mut Ctx<'_>,
    docs: &mut [SeedDoc],
    sync: mutation::Sync,
    ext: &mut Extended,
    asked: &[StepRequest],
) {
    for (d, doc) in docs.iter_mut().enumerate().filter(|(_, d)| d.current != d.clean) {
        let Ok(change) = mutation::restore_change(&doc.current, &doc.clean, ext.encoding, sync) else { break };
        doc.version += 1;
        ext.record(&ctx.s, asked, d, ctx.s.elapsed(), doc.version, doc.clean.clone());
        if ctx.s.notify("textDocument/didChange", Some(did_change(&doc.uri, doc.version, &[change]))).await.is_err() {
            break;
        }
        doc.current = doc.clean.clone();
    }
    leave_extended(ctx, ext, asked).await;
}

/// Leaves, then judges the checks the scenario extends over what was read.
async fn leave_extended(ctx: &mut Ctx<'_>, ext: &mut Extended, asked: &[StepRequest]) {
    if let Some(summary) = &mut ctx.mutation {
        summary.shutdown_at = Some(ctx.s.elapsed());
    }
    let end = leave(ctx).await;
    judge_extended(ctx, ext, asked, end);
}

/// D1, D2 and D6 over what the mutation scenario read about the seed
/// documents, from the first `didOpen` to `end`, when lspcheck stopped
/// waiting for shutdown's reply or its write failed ([design](../docs/source-mutations.md#verdict-rules)).
/// D1 and D2 are reported once a document was opened, D6 once a
/// `selectionRange` was asked. K1's request metadata is retained until
/// cleanup's final stdout drain, and it contributes only a MethodNotFound, or
/// an error when output missed after its requests could have held one: an
/// unanswered request is M2's, never K1's error. [`run`] combines these with
/// the verdicts the checks' own scenarios give.
fn judge_extended(ctx: &mut Ctx<'_>, ext: &mut Extended, asked: &[StepRequest], end: Duration) {
    let Some(opened_at) = ext.opened_at else { return };
    ext.judge(&ctx.s, asked, Some(end));
    let encoding = ext.encoding;
    let ext = &*ext;
    ctx.report_judged("D1", opened_at, end, |why| documents::judge_d1(encoding, &ext.positions, why));
    ctx.method_causes(documents::d1_methods(&ext.positions));
    ctx.report_judged("D2", opened_at, end, |why| documents::judge_d2(&ext.docs, &ext.published, why));
    if asked.iter().any(|a| a.method == SELECTION_RANGE) {
        ctx.report_judged("D6", opened_at, end, |why| documents::judge_d6(&ext.selection, why));
        ctx.selection_causes(&ext.selection);
    }
    // Each publish D2 fails, by the case it was read in.
    let seen = documents::d2_each(&ext.docs, &ext.published);
    let d2 = seen.iter().zip(&ext.published_cases).filter_map(|(seen, case)| {
        let failed = matches!(seen, documents::D2Seen::Unsent(_));
        case.filter(|_| failed).map(|case| Trouble::new(case, "D2", Verdict::Fail, PUBLISH_DIAGNOSTICS))
    });
    let troubles: Vec<Trouble> = ext.troubles.iter().cloned().chain(d2).collect();
    if let Some(m) = &mut ctx.mutation {
        m.troubles.extend(troubles);
    }
    ctx.k1_pending = Some(K1Pending::Mutation {
        asked: asked
            .iter()
            .filter(|a| {
                !matches!(a.outcome, StepOutcome::Undelivered(_))
                    && a.params
                        .pointer("/textDocument/uri")
                        .and_then(Value::as_str)
                        .is_some_and(|uri| ext.docs.iter().any(|doc| documents::same_uri(&doc.uri, uri)))
            })
            .map(|a| MutationAsked {
                id: a.id.clone(),
                at: a.at,
                method: a.method,
                label: format!("{} in {}", a.method, a.place()),
                case: a.case,
            })
            .collect(),
        withdrawable: ext.withdrawable.clone(),
    });
}

/// How many MethodNotFound answers a mutation K1 failure names.
const K1_NAMED: usize = 3;

const SELECTION_RANGE: &str = "textDocument/selectionRange";

/// M1: the server neither exited nor closed its output after the first
/// mutation's `didChange` was fully written and before `shutdown`. A run
/// the written-bytes cap stopped early (`capped`) can still fail, but not
/// pass: the cases it didn't run are unjudged.
fn judge_m1(ctx: &mut Ctx<'_>, summary: &MutationSummary, versions: u64, lost: Option<(Lost, String)>, capped: bool) {
    let stopped = summary.stopped.as_ref().map(|why| format!("; no further case started: {why}")).unwrap_or_default();
    match (lost, summary.first_change) {
        (Some((Lost::Gone(why), place)), Some(_)) => ctx.fail("M1", format!("{why} during {place}")),
        (Some((Lost::Gone(why), _)), None) => {
            ctx.report("M1", Verdict::Error, format!("before the first mutation: {why}"));
        }
        (Some((Lost::Uninspected(why), place)), _) => ctx.report(
            "M1",
            Verdict::Error,
            format!("lspcheck stopped reading the server's output during {place}, so it can't tell whether the server survived: {why}"),
        ),
        (Some((Lost::Undelivered(why), place)), _) => {
            ctx.report("M1", Verdict::Error, format!("{why} during {place}, and the server didn't exit"));
        }
        (Some((Lost::AfterWithheld(why), place)), _) => {
            ctx.report("M1", Verdict::Error, format!("{why} during {place}, so it isn't held against the server"));
        }
        // A run the cap stopped early leaves cases unjudged: the detail is
        // the same, with why no further case started.
        (None, None) => ctx.report(
            "M1",
            if capped { Verdict::Error } else { Verdict::NotExercised },
            format!("no case ran{}", summary.stopped.as_ref().map(|w| format!(": {w}")).unwrap_or_default()),
        ),
        (None, Some(_)) => ctx.report(
            "M1",
            if capped { Verdict::Error } else { Verdict::Pass },
            format!(
                "the server kept running through {} case(s) and {versions} mutated or restored version(s){stopped}",
                summary.cases_run
            ),
        ),
    }
}

/// M2: every request delivered after a mutation got a response within
/// `--timeout`. A request pending when the server exited is M1's. A run the
/// written-bytes cap stopped early (`capped`) can still fail, but not pass.
/// A failure's detail is settled with the verdict, so it names a request whose
/// wait lspcheck read in full whenever one of them may have hidden a reply.
fn judge_m2(ctx: &mut Ctx<'_>, asked: &[StepRequest], capped: Option<&str>) {
    // The baseline's probes were sent before the first mutation.
    let asked: Vec<&StepRequest> = asked.iter().filter(|r| r.case.is_some()).collect();
    let unanswered: Vec<&StepRequest> =
        asked.iter().copied().filter(|r| matches!(r.outcome, StepOutcome::Unanswered)).collect();
    if let Some(first) = unanswered.first() {
        let suffix = format!(" got no response within {} s (--timeout)", seconds(ctx.cfg.request_timeout));
        let more = if unanswered.len() > 1 { format!(" and {} more", unanswered.len() - 1) } else { String::new() };
        ctx.fail_absent_between(
            "M2",
            first.at,
            first.deadline_at,
            format!("{} in {}{suffix}{more}", first.method, first.place()),
        );
        let windows: Vec<(Duration, Duration)> = unanswered[1..].iter().map(|r| (r.at, r.deadline_at)).collect();
        let r = ctx.results.last_mut().expect("just reported");
        r.absent_at.extend(windows);
        // Settling rebuilds the detail, naming the first request whose wait
        // lspcheck read in full if another may have hidden a reply.
        r.absent_detail = Some(AbsentDetail::first(
            unanswered.iter().map(|r| format!("{} in {}", r.method, r.place())).collect(),
            suffix,
        ));
        return;
    }
    let trouble = asked.iter().find_map(|r| match &r.outcome {
        StepOutcome::Undelivered(why) => Some(why.clone()),
        StepOutcome::Uninspected(why) => {
            Some(format!("lspcheck couldn't inspect every response to {} ({why})", r.method))
        }
        _ => None,
    });
    if let Some(why) = trouble {
        return ctx.report("M2", Verdict::Error, why);
    }
    let answered: Vec<Option<i64>> = asked
        .iter()
        .filter_map(|r| match r.outcome {
            StepOutcome::Answered(code) => Some(code),
            _ => None,
        })
        .collect();
    if let Some(why) = capped {
        let detail =
            format!("{} request(s) after a mutation got a response, but the run stopped early: {why}", answered.len());
        return ctx.report("M2", Verdict::Error, detail);
    }
    if answered.is_empty() {
        return ctx.report("M2", Verdict::NotExercised, "no request was answered or left unanswered after a mutation");
    }
    let mut codes: Vec<(i64, usize)> = Vec::new();
    for code in answered.iter().flatten() {
        match codes.iter_mut().find(|(c, _)| c == code) {
            Some((_, n)) => *n += 1,
            None => codes.push((*code, 1)),
        }
    }
    codes.sort();
    let errors = if codes.is_empty() {
        "none with an error".to_string()
    } else {
        let list: Vec<String> = codes.iter().map(|(c, n)| format!("{c} ×{n}")).collect();
        format!("errors by code: {}", list.join(", "))
    };
    ctx.pass_with("M2", format!("all {} request(s) after a mutation got a response; {errors}", answered.len()));
}

/// M3: after each restoration, every stable probe met the
/// [recovery comparison rules](../docs/source-mutations.md#step-5). A
/// failure needs an expectation the profile states and complete evidence;
/// a recovery not seen otherwise is an error. `interrupted` says how the run
/// lost the server during a case, and `capped` why the written-bytes cap
/// stopped it, if either did.
fn judge_m3(ctx: &mut Ctx<'_>, rec: &Recovery, interrupted: Option<&str>, capped: Option<&str>) {
    let mut notes = String::new();
    if !rec.unused.is_empty() {
        notes.push_str(&format!("; not used: {}", rec.unused.join("; ")));
    }
    if let Some(why) = &rec.unsettled {
        notes.push_str(&format!("; {why}"));
    }
    if rec.stable.is_empty() && !rec.pushes_pending {
        let why = if rec.unused.is_empty() { "the profile names none".to_string() } else { rec.unused.join("; ") };
        let unsettled = rec.unsettled.as_ref().map(|why| format!("; {why}")).unwrap_or_default();
        return ctx.report(
            "M3",
            Verdict::NotExercised,
            format!("no recovery probe had a stable baseline: {why}{unsettled}"),
        );
    }
    let mut fails = Vec::new();
    let mut errors: Vec<String> = rec.contradicted.iter().cloned().collect();
    // Each case's own outcomes, by probe, settled as M3's verdict is; a
    // baseline lspcheck can't vouch for names none.
    let mut troubles = Vec::new();
    let mut recovered = Vec::new();
    let mut slowest: Option<(Duration, u64, usize, bool)> = None;
    // A publish labelled with version 1 read after the first mutation, and
    // before a change to another seed document, that differs (held only to
    // no_errors, has an Error), or one lspcheck may have missed, leaves the
    // probe without a stable baseline, as if read before.
    let pushed: Vec<Option<PushBaseline>> = rec.stable.iter().map(|s| rec.push_baseline(s)).collect();
    let unstable: Vec<Option<String>> = pushed
        .iter()
        .map(|p| p.as_ref().and_then(|p| p.unstable(&ctx.s.messages, |from, to| ctx.s.missed_output_within(from, to))))
        .collect();
    for c in &rec.cases {
        for (i, outcome) in c.outcomes.iter().enumerate() {
            let stable = &rec.stable[i];
            if let Some(why) = stable.baseline_window.and_then(|(from, to)| ctx.s.incomplete_within(from, to)) {
                errors.push(format!(
                    "case {}: {}: lspcheck may have missed a publishDiagnostics before the first mutation, because {why}",
                    c.case, stable.label
                ));
                continue;
            }
            if let Some(why) = &unstable[i] {
                errors.push(format!("case {}: {why}", c.case));
                continue;
            }
            match outcome {
                ProbeEnd::Recovered { after, terminal, .. } => {
                    if slowest.is_none_or(|(t, ..)| *after > t) {
                        slowest = Some((*after, c.case, i, *terminal));
                    }
                    // As M3's pass: only with nothing missed in its windows.
                    let windows: Vec<_> = c.windows(i).chain(stable.baseline_window).collect();
                    if windows.iter().all(|&(from, to)| ctx.s.incomplete_within(from, to).is_none()) {
                        let mut t = Trouble::new(c.case, "M3", Verdict::Pass, &stable.label);
                        t.result.unless_missed = Some(Recheck::Recovered {
                            pushed: pushed[i].iter().cloned().collect(),
                            then: Box::new(Recheck::UnlessMissed {
                                windows,
                                output_only: false,
                                verdict: Verdict::Error,
                                detail: MISSED.into(),
                            }),
                        });
                        recovered.push(t);
                    } else {
                        recovered.push(Trouble::new(c.case, "M3", Verdict::Error, &stable.label));
                    }
                }
                // A failure rests on nothing having superseded the deciding answer.
                ProbeEnd::Failed { detail, from, to } => match ctx.s.incomplete_within(*from, *to) {
                    Some(why) => {
                        errors.push(format!("inconclusive, because {why}: {detail}"));
                        troubles.push(Trouble::new(c.case, "M3", Verdict::Error, &stable.label));
                    }
                    None => {
                        let failure = RecoveryFailure {
                            detail: detail.clone(),
                            windows: std::iter::once((*from, *to)).chain(stable.baseline_window).collect(),
                            pushed: pushed[i].clone(),
                        };
                        let mut t = Trouble::new(c.case, "M3", Verdict::Fail, &stable.label);
                        t.result.unless_missed = Some(Recheck::Failures(vec![failure.clone()]));
                        troubles.push(t);
                        fails.push(failure);
                    }
                },
                ProbeEnd::Unseen(why) => {
                    errors.push(why.clone());
                    troubles.push(Trouble::new(c.case, "M3", Verdict::Error, &stable.label));
                }
            }
        }
    }
    if let Some(m) = &mut ctx.mutation {
        m.troubles.extend(troubles);
        m.recovered.extend(recovered);
    }
    if let Some(why) = interrupted {
        errors.push(format!("the run stopped before every case's recovery was judged: {why}"));
    }
    errors.extend(capped.map(str::to_owned));
    let more = |n: usize| if n > 1 { format!("; and {} more", n - 1) } else { String::new() };
    if let Some(failure) = fails.first() {
        ctx.fail("M3", format!("{}{}", failure.detail, more(fails.len())));
        ctx.results.last_mut().expect("just reported").unless_missed = Some(Recheck::Failures(fails));
        return;
    }
    if let Some(first) = errors.first() {
        return ctx.report("M3", Verdict::Error, format!("{first}{}{notes}", more(errors.len())));
    }
    let Some((after, case, i, terminal)) = slowest else {
        return ctx.report("M3", Verdict::NotExercised, format!("no case reached its restoration{notes}"));
    };
    let probes: Vec<&str> = rec.stable.iter().map(|s| s.label.as_str()).collect();
    let pass = format!(
        "all {} case(s) that reached their restoration recovered; probes: {}; slowest recovery {} s after the \
         restoration ({} in case {case}{}){notes}",
        rec.cases.len(),
        probes.join(", "),
        seconds_3(after),
        rec.stable[i].label,
        if terminal { ", seen by its terminal probe" } else { "" }
    );
    // A recovery seen stands, but what lspcheck missed in a recovery window
    // could have been a failure.
    let unless = |why: &str| {
        format!(
            "nothing failed, but lspcheck may have missed evidence in a recovery window or pushed baseline, because {why}: {pass}"
        )
    };
    let windows: Vec<_> = rec
        .cases
        .iter()
        .flat_map(|c| (0..c.outcomes.len()).flat_map(|i| c.windows(i)))
        .chain(rec.stable.iter().filter_map(|s| s.baseline_window))
        .collect();
    match windows.iter().find_map(|&(from, to)| ctx.s.incomplete_within(from, to)) {
        Some(why) => ctx.report("M3", Verdict::Error, unless(&why)),
        None => {
            ctx.pass_with("M3", pass.clone());
            let r = ctx.results.last_mut().expect("just reported");
            r.unless_missed = Some(Recheck::Recovered {
                pushed: pushed.into_iter().flatten().collect(),
                then: Box::new(Recheck::UnlessMissed {
                    windows,
                    output_only: false,
                    verdict: Verdict::Error,
                    detail: unless(MISSED),
                }),
            });
        }
    }
}

/// The position encodings lspcheck offers unless a profile changes them.
const OFFERED_ENCODINGS: [&str; 3] = ["utf-8", "utf-32", "utf-16"];

/// The `capabilities.general.positionEncodings` in these `initialize`
/// params: none when it is absent or not an array of strings.
fn offered_encodings(params: &Value) -> Vec<String> {
    let offer = params.pointer("/capabilities/general/positionEncodings").and_then(Value::as_array);
    let names = offer.and_then(|o| o.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>());
    names.unwrap_or_default()
}

/// L2's verdict and detail on an initialize result, given the
/// `positionEncodings` sent with it.
fn judge_l2(reply: &Message, offered: &[String]) -> (Verdict, String) {
    let Kind::Response { outcome: Outcome::Result(result), .. } = &reply.kind else { unreachable!() };
    let Some(caps) = result.get("capabilities") else {
        return (Verdict::Fail, "the result has no capabilities".into());
    };
    if !caps.is_object() {
        return (Verdict::Fail, format!("capabilities is {caps}, not an object"));
    }
    judge_encoding(caps, offered)
}

/// L2's rule on the `positionEncoding` in an initialize result's
/// capabilities object, given the `positionEncodings` sent with it.
/// A first initialize whose wait ended without a reply: its id, the offer
/// it made, when it was sent and when the wait ended.
struct L2Unseen {
    id: Id,
    offered: Vec<String>,
    since: Duration,
    until: Duration,
}

/// L2's encoding rule on a first initialize answered only after its wait
/// ended (read later, even during cleanup), and why its result may have been
/// missed instead, if no result was read and lspcheck missed output while it
/// waited.
fn late_l2(
    f: &Finish,
    u: L2Unseen,
    l2_encoding: Option<(Verdict, String)>,
) -> (Option<(Verdict, String)>, Option<String>) {
    let late = f.messages.iter().find(|(at, m)| *at >= u.since && m.response_id() == Some(&u.id));
    let Some((_, reply)) = late else {
        return (l2_encoding, f.missed_output_within(u.since, u.until));
    };
    let judged = initialize_capabilities(reply).filter(|c| c.is_object()).map(|caps| {
        let (verdict, detail) = judge_encoding(caps, &u.offered);
        let when = "in an initialize result read after --startup-timeout ran out";
        (verdict, if detail.is_empty() { detail } else { format!("{detail}, {when}") })
    });
    (judged.or(l2_encoding), None)
}

fn judge_encoding(caps: &Value, offered: &[String]) -> (Verdict, String) {
    // Only a profile changes the offer; name it, since it isn't lspcheck's.
    let note = if offered == OFFERED_ENCODINGS { String::new() } else { format!("the profile offered {offered:?}") };
    match caps.get("positionEncoding") {
        None => (Verdict::Pass, note),
        Some(Value::String(enc)) if offered.contains(enc) => (Verdict::Pass, note),
        // The spec lets a server assume UTF-16 when the client leaves it out.
        Some(Value::String(enc)) if enc == "utf-16" => (
            Verdict::Pass,
            format!(
                "positionEncoding \"utf-16\" wasn't in the offer {offered:?}, but clients always support UTF-16 (LSP 3.17, general.positionEncodings)"
            ),
        ),
        Some(other) => (Verdict::Fail, format!("positionEncoding {other} is not one of the offered {offered:?}")),
    }
}

/// The scenarios whose server started, with what they observed.
fn observed(runs: &[ScenarioRun]) -> impl Iterator<Item = (&'static str, &Observations)> {
    runs.iter().filter_map(|r| r.observed.as_ref().map(|o| (r.name, o)))
}

/// A verdict for a cross-cutting check from per-scenario failures.
/// `uses_frames`: whether skipped frames could hide a failure of this check.
fn cross(id: &str, runs: &[ScenarioRun], failures: Vec<String>, pass_detail: &str, uses_frames: bool) -> CheckResult {
    if !failures.is_empty() {
        return result("all", id, Verdict::Fail, failures.join("; "));
    }
    if observed(runs).next().is_none() {
        return startup_blocked("all", id, "no scenario could start the server");
    }
    if uses_frames && let Some((name, (_, why))) = observed(runs).find_map(|(n, o)| o.limit.as_ref().map(|l| (n, l))) {
        return result("all", id, Verdict::Error, format!("inconclusive: in {name}, {why}"));
    }
    result("all", id, Verdict::Pass, pass_detail)
}

fn judge_f1(runs: &[ScenarioRun]) -> CheckResult {
    let mut causes = BTreeSet::new();
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let (at, p) = o.problems.first()?;
            // The detail shows only the first problem in each scenario.
            for (_, problem) in &o.problems {
                causes.insert(match problem {
                    Problem::Garbage(_) => "stray-bytes",
                    Problem::BadHeader { .. } => "bad-header",
                    Problem::NotJson { .. } => "invalid-json",
                    Problem::Truncated { .. } => "truncated-body",
                });
            }
            let more = o.problems.len() - 1;
            let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
            Some(format!("in {name} at {} ms: {p}{tail}", at.as_millis()))
        })
        .collect();
    let mut r = cross("F1", runs, failures, "", true);
    r.causes = causes.into_iter().map(str::to_owned).collect();
    // lspcheck may have cut the frame short itself, and a Content-Length
    // larger than the body that was coming looks the same.
    if r.verdict == Verdict::Pass
        && let Some((name, (at, why))) = observed(runs).find_map(|(n, o)| o.cut_short.as_ref().map(|c| (n, c)))
    {
        return result("all", "F1", Verdict::Error, format!("inconclusive: in {name} at {} ms, {why}", at.as_millis()));
    }
    r
}

fn judge_f2(runs: &[ScenarioRun]) -> CheckResult {
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let (at, what) = o.miscounted.first()?;
            let more = o.miscounted.len() - 1;
            let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
            Some(format!("in {name} at {} ms: {what}{tail}", at.as_millis()))
        })
        .collect();
    let r = cross("F2", runs, failures, "", true);
    if r.verdict == Verdict::Pass
        && let Some((name, o)) = observed(runs).find(|(_, o)| o.unchecked > 0)
    {
        return result(
            "all",
            "F2",
            Verdict::Error,
            format!(
                "inconclusive: in {name}, lspcheck couldn't finish checking {} unreadable frame(s) within its limits",
                o.unchecked
            ),
        );
    }
    if r.verdict == Verdict::Pass && observed(runs).all(|(_, o)| o.non_ascii.is_none()) {
        return result(
            "all",
            "F2",
            Verdict::NotExercised,
            "no frame the server sent had non-ASCII text in its body (escaping it as \\u is lawful)",
        );
    }
    r
}

fn judge_f8(runs: &[ScenarioRun]) -> CheckResult {
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let (at, value) = o
                .content_types
                .iter()
                .find(|(_, v)| transport::charset(v).is_some_and(|c| c != "utf-8" && c != "utf8"))?;
            Some(format!("in {name} at {} ms: Content-Type {value:?}", at.as_millis()))
        })
        .collect();
    cross("F8", runs, failures, "", true)
}

/// `r`, or an error when it would pass but an unreadable message might
/// have been a response or message the check judges.
fn unless_unreadable(runs: &[ScenarioRun], r: CheckResult) -> CheckResult {
    if r.verdict != Verdict::Pass {
        return r;
    }
    if let Some((name, (at, why))) = observed(runs).find_map(|(n, o)| o.undecoded.as_ref().map(|u| (n, u))) {
        return result("all", r.id, Verdict::Error, format!("inconclusive: in {name} at {} ms, {why}", at.as_millis()));
    }
    let unread = observed(runs).find_map(|(name, o)| {
        let problem = o.problems.iter().find(|(_, p)| !matches!(p, Problem::Garbage(_))).map(|(at, _)| *at);
        problem.or(o.cut_short.as_ref().map(|(at, _)| *at)).map(|at| (name, at))
    });
    match unread {
        Some((name, at)) => CheckResult {
            verdict: Verdict::Error,
            detail: format!("inconclusive: in {name} at {} ms, a frame couldn't be read (see F1)", at.as_millis()),
            ..r
        },
        None => r,
    }
}

fn judge_j1(runs: &[ScenarioRun]) -> CheckResult {
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let bad: Vec<&Unmatched> = o.unmatched.iter().filter(|u| u.loose.is_some()).collect();
            let first = bad.first()?;
            let more = bad.len() - 1;
            let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
            let sent = first.loose.as_ref().expect("filtered for a loosely equal id");
            Some(format!(
                "in {name} at {} ms: a response id {} where lspcheck sent {sent}{tail}",
                first.at.as_millis(),
                first.id
            ))
        })
        .collect();
    let r = unless_unreadable(runs, cross("J1", runs, failures, "", true));
    if r.verdict != Verdict::Pass {
        return r;
    }
    // A matching value proves little unless both JSON types were seen: a
    // server that always answers with a number would pass every numeric id.
    let answered: Vec<&Id> = observed(runs).flat_map(|(_, o)| o.answered.iter().map(|(_, id)| id)).collect();
    let numbers = answered.iter().any(|id| matches!(id, Id::Num { .. }));
    let strings = answered.iter().any(|id| matches!(id, Id::Str(_)));
    if numbers && strings {
        return r;
    }
    let missing = match (numbers, strings) {
        (false, false) => "a numeric or a string",
        (false, true) => "a numeric",
        _ => "a string",
    };
    result("all", "J1", Verdict::NotExercised, format!("no request with {missing} id was answered with exactly its id"))
}

/// Whether an unmatched response breaks J2, rather than being lawful (a
/// null id) or J1's finding (an id only loosely equal to one sent).
fn j2_blames(u: &Unmatched) -> bool {
    u.loose.is_none() && u.id != Id::Null && !u.aborted && (u.duplicate || u.early || u.unsent)
}

fn describe_unmatched(u: &Unmatched) -> String {
    // An early reply may also have a matching answer later. It still
    // arrived before the request, so isn't a second answer to it.
    if u.early {
        format!("a response id {} read before its request was sent", u.id)
    } else if u.duplicate {
        format!("a second response for id {}, whose request was already answered", u.id)
    } else {
        format!("a response id {}, which lspcheck never sent", u.id)
    }
}

fn judge_j2(runs: &[ScenarioRun]) -> CheckResult {
    let mut causes = BTreeSet::new();
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let mut bad = o.unmatched.iter().filter(|u| j2_blames(u)).inspect(|u| {
                causes.insert(if u.early {
                    "early-reply"
                } else if u.duplicate {
                    "duplicate-reply"
                } else {
                    "unsent-id"
                });
            });
            let first = bad.next()?;
            let more = bad.count();
            let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
            Some(format!("in {name} at {} ms: {}{tail}", first.at.as_millis(), describe_unmatched(first)))
        })
        .collect();
    let mut r = unless_unreadable(runs, cross("J2", runs, failures, "", true));
    r.causes = causes.into_iter().map(str::to_owned).collect();
    if r.verdict != Verdict::Pass {
        return r;
    }
    if observed(runs).all(|(_, o)| o.answered.is_empty() && o.unmatched.is_empty()) {
        return result("all", "J2", Verdict::NotExercised, "the server sent no response lspcheck could judge");
    }
    r
}

/// The scenarios whose input is all well-formed, so a response without an id
/// answers some notification. `framing` and `content-type` are left out
/// because their variants can make a server misread the input (a null-id
/// ParseError is then lawful), and `pre-initialize` because L1 judges what
/// happens there.
const J3_SCENARIOS: &[&str] = &[
    "lifecycle",
    "json-rpc",
    "odd-ids",
    "after-initialize",
    "after-shutdown",
    "cancellation",
    "documents",
    "wrong-params",
    "large-document",
    "capabilities",
    "end-of-input",
    "exit-without-shutdown",
    MUTATION,
];

/// J3 across the scenarios in [`J3_SCENARIOS`]: no response without an id
/// (`id` missing or null) is read after `initialized`, to the end of the
/// session (a reply to `exit` answers a notification too), or until a write
/// of lspcheck's stopped partway through a frame: the server may answer that
/// malformed input with a null-id error. The `not-json` scenario is excluded
/// because its complete body is deliberately not JSON. A write that stopped
/// partway through a frame also stops the J3 window and makes evidence incomplete.
fn judge_j3(runs: &[ScenarioRun]) -> CheckResult {
    let mut failures = Vec::new();
    let mut incomplete: Option<(&'static str, String)> = None;
    let mut exercise: Option<(Verdict, String)> = None;
    for (name, o) in observed(runs).filter(|(name, _)| J3_SCENARIOS.contains(name)) {
        if name == "json-rpc" {
            exercise = o.j3_exercise.clone();
        }
        let Some(from) = o.initialized_at else { continue };
        let to = o.abandoned_at.unwrap_or(Duration::MAX);
        if let Some((at, what)) = o.messages.iter().find_map(|(at, m)| {
            if *at < from || *at >= to {
                return None;
            }
            reply_to_notification(m).map(|what| (*at, what))
        }) {
            failures.push(format!("in {name} at {} ms, a notification was answered: {what}", at.as_millis()));
        }
        if incomplete.is_none()
            && let Some(why) = &o.j3_incomplete
        {
            incomplete = Some((name, why.clone()));
        }
    }
    if !failures.is_empty() {
        return result("all", "J3", Verdict::Fail, failures.join("; "));
    }
    match exercise {
        Some((Verdict::Error, why)) => return result("all", "J3", Verdict::Error, why),
        Some((Verdict::Fail, why)) => return result("all", "J3", Verdict::Fail, why),
        Some((Verdict::Pass, _)) => {}
        Some(_) => unreachable!("check_j3 returns a pass, failure or error"),
        None => {
            let detail = "the json-rpc scenario didn't send its unknown notifications, so J3 wasn't exercised";
            if observed(runs).next().is_none() {
                return startup_blocked("all", "J3", detail);
            }
            return result("all", "J3", Verdict::Error, detail);
        }
    }
    if let Some((name, why)) = incomplete {
        return result("all", "J3", Verdict::Error, format!("inconclusive: in {name}, {why}"));
    }
    result("all", "J3", Verdict::Pass, "no response answered a notification")
}

/// Why a message's `params`, if it has one, isn't a structured value.
fn params_problem(m: &Message) -> Option<String> {
    let params = m.value.get("params")?;
    if params.is_object() || params.is_array() {
        return None;
    }
    Some(format!(
        "params is {}, not an object or an array: {}",
        params,
        session::preview(m.value.to_string().as_bytes())
    ))
}

/// Why a response's outcome isn't well formed, if it is a response and it
/// isn't: it needs exactly one of `result` (any value) and `error`, and the
/// error an integer `code` and a string `message`. J5 judges this; a check
/// that waits for an answer doesn't take such a response for one.
fn answer_problem(m: &Message) -> Option<String> {
    match &m.kind {
        Kind::Response { outcome: Outcome::Malformed(why), .. } => Some(format!("a response that {why}")),
        Kind::Response { outcome: Outcome::Error { code: None, error, .. }, .. } => {
            Some(format!("an error whose code isn't an integer: {}", session::preview(error.to_string().as_bytes())))
        }
        Kind::Response { outcome: Outcome::Error { code: Some(code), .. }, .. } if i32::try_from(*code).is_err() => {
            Some(format!("an error code {code}, outside LSP's integer range"))
        }
        Kind::Response { outcome: Outcome::Error { message: None, error, .. }, .. } => {
            Some(format!("an error whose message isn't a string: {}", session::preview(error.to_string().as_bytes())))
        }
        _ => None,
    }
}

/// Whether `m` is a response with a well-formed outcome (see [`answer_problem`]).
/// Only the checks that wait for an answer ask; the session's matcher takes
/// any response with the id, so one malformed reply doesn't stall later waits.
fn is_answer(m: &Message) -> bool {
    matches!(m.kind, Kind::Response { .. }) && answer_problem(m).is_none()
}

/// Why a message isn't a well-formed JSON-RPC 2.0 envelope, if it isn't.
fn envelope_problem(m: &Message) -> Option<String> {
    if let Some(why) = answer_problem(m) {
        return Some(why);
    }
    match &m.kind {
        Kind::Invalid(why) => Some(format!("an invalid message: {why}")),
        // A response's id is a string, a number or null. Numbers must be whole
        // and in LSP's integer range (signed 32-bit): `2.0` is an integer id,
        // `2.5` and `2147483648` aren't.
        Kind::Response { id: Id::Other(raw), .. } => {
            Some(format!("a response with id {raw}, which is neither a string, a number nor null"))
        }
        Kind::Response { id: id @ Id::Num { raw, .. }, .. } if !id.is_lsp_integer() => {
            Some(format!("a response with id {raw}, which isn't an integer in LSP's range"))
        }
        Kind::Request { id, .. } => match id {
            Id::Null => Some("a request with id null".into()),
            Id::Other(raw) => Some(format!("a request with id {raw}, which is neither a string nor a number")),
            Id::Num { raw, .. } if !id.is_lsp_integer() => {
                Some(format!("a request with id {raw}, which isn't an integer in LSP's range"))
            }
            _ => params_problem(m),
        },
        Kind::Notification { .. } => params_problem(m),
        _ => None,
    }
}

/// J5's detail stops at the first problem in a message. Collect independent
/// violations from the original fields so fixing one doesn't expose another
/// as apparently new. Only called for messages J5 already rejected.
fn envelope_causes(value: &Value, causes: &mut BTreeSet<&'static str>) {
    let Some(obj) = value.as_object() else {
        causes.insert(if value.is_array() { "batch" } else { "non-object" });
        return;
    };
    let integer = |v: &Value| v.as_number().and_then(message::integer_value).is_some_and(|n| i32::try_from(n).is_ok());
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        causes.insert("jsonrpc");
    }
    if let Some(method) = obj.get("method") {
        if !method.is_string() {
            causes.insert("method");
        }
        if obj.get("params").is_some_and(|p| !p.is_object() && !p.is_array()) {
            causes.insert("params");
        }
        if let Some(id) = obj.get("id")
            && !id.is_string()
            && !integer(id)
        {
            causes.insert(match id {
                Value::Null => "request-id-null",
                Value::Number(_) => "request-id-range",
                _ => "request-id-type",
            });
        }
    } else if let Some(id) = obj.get("id") {
        if !id.is_string() && !id.is_null() && !integer(id) {
            causes.insert(if id.is_number() { "response-id-range" } else { "response-id-type" });
        }
        let result = obj.contains_key("result");
        if let Some(error) = obj.get("error") {
            if result {
                causes.insert("result-and-error");
            }
            if !error.get("code").is_some_and(integer) {
                causes.insert("error-code");
            }
            if !error.get("message").is_some_and(Value::is_string) {
                causes.insert("error-message");
            }
        } else if !result {
            causes.insert("missing-outcome");
        }
    } else {
        causes.insert("missing-method-or-id");
    }
}

fn judge_j5(runs: &[ScenarioRun]) -> CheckResult {
    let mut causes = BTreeSet::new();
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let mut bad = o.messages.iter().filter_map(|(at, m)| {
                let why = envelope_problem(m)?;
                envelope_causes(&m.value, &mut causes);
                Some((at, why))
            });
            let (at, why) = bad.next()?;
            let more = bad.count();
            let tail = if more > 0 { format!(" (and {more} more)") } else { String::new() };
            Some(format!("in {name} at {} ms: {why}{tail}", at.as_millis()))
        })
        .collect();
    let mut r = unless_unreadable(runs, cross("J5", runs, failures, "", true));
    r.causes = causes.into_iter().map(str::to_owned).collect();
    if r.verdict != Verdict::Pass {
        return r;
    }
    if observed(runs).all(|(_, o)| o.messages.is_empty()) {
        return result("all", "J5", Verdict::NotExercised, "the server sent no readable message");
    }
    r
}

/// The first time the server reused the id of one of its own requests while
/// that request was still unanswered: before lspcheck began writing its
/// answer, or when lspcheck never answered it in full. For a completed answer,
/// the server may have read it any time after writing began, before reusing
/// the id, which JSON-RPC allows.
fn reused_server_id(requests: &[ServerRequest]) -> Option<(&ServerRequest, &ServerRequest)> {
    let mut by_id: HashMap<&Id, (Option<&ServerRequest>, Option<&ServerRequest>)> = HashMap::new();
    for later in requests {
        let (unanswered, latest) = by_id.entry(&later.id).or_default();
        if let Some(earlier) = unanswered.or(latest.filter(|r| r.answer_began.is_none_or(|began| later.at < began))) {
            return Some((earlier, later));
        }
        if later.answered_at.is_none() {
            *unanswered = Some(later);
        }
        if latest.is_none_or(|r| r.answer_began < later.answer_began) {
            *latest = Some(later);
        }
    }
    None
}

/// How the server went on after lspcheck answered one of its requests:
/// `Some(true)` when it answered a request lspcheck sent after the answer,
/// `Some(false)` when lspcheck sent requests after it and none was answered,
/// `None` when lspcheck sent none.
fn served_after(o: &Observations, answered_at: Duration) -> Option<bool> {
    let mut later = o.sent.iter().filter(|(sent, _)| *sent >= answered_at).peekable();
    later.peek()?;
    Some(later.any(|(_, id)| o.answered.iter().any(|(_, a)| a == id)))
}

fn judge_j7(runs: &[ScenarioRun]) -> CheckResult {
    let failures = observed(runs)
        .filter_map(|(name, o)| {
            let (earlier, later) = reused_server_id(&o.server_requests)?;
            let when = match earlier.answered_at {
                Some(_) => "before lspcheck had begun answering it",
                None => "which lspcheck never answered in full",
            };
            Some(format!(
                "in {name} at {} ms: the server's {} request reused id {} of its {} request read at {} ms, {when}",
                later.at.as_millis(),
                later.method,
                later.id,
                earlier.method,
                earlier.at.as_millis(),
            ))
        })
        .collect();
    let r = unless_unreadable(runs, cross("J7", runs, failures, "", true));
    if r.verdict != Verdict::Pass {
        return r;
    }
    let total: usize = observed(runs).map(|(_, o)| o.server_requests.len()).sum();
    if total == 0 {
        return result("all", "J7", Verdict::NotExercised, "the server sent lspcheck no requests");
    }
    // The server going quiet after an answer can't be pinned on the answer:
    // something else lspcheck sent may have stopped it. Only an answer the
    // server is seen to have gone on from counts, as a pass.
    let (mut served, mut silent) = (0, None);
    for (name, o) in observed(runs) {
        for r in &o.server_requests {
            match r.answered_at.and_then(|at| served_after(o, at)) {
                Some(true) => served += 1,
                Some(false) => {
                    silent.get_or_insert((name, r));
                }
                None => {}
            }
        }
    }
    match (served, silent) {
        (0, Some((name, r))) => result(
            "all",
            "J7",
            Verdict::Error,
            format!(
                "inconclusive: in {name}, after lspcheck answered the server's {} request (read at {} ms), the \
                 server answered none of lspcheck's later requests (see the checks that sent them), and no other \
                 answer was followed by one it answered",
                r.method,
                r.at.as_millis()
            ),
        ),
        (0, None) => result(
            "all",
            "J7",
            Verdict::NotExercised,
            format!(
                "the server sent {total} request(s), but lspcheck sent no request of its own after answering one, \
                 so whether the server keeps serving after an answer wasn't seen"
            ),
        ),
        (served, _) => result(
            "all",
            "J7",
            Verdict::Pass,
            format!(
                "{total} server request(s), no unanswered id reused; the server answered lspcheck's later requests \
                 after {served} of lspcheck's answers"
            ),
        ),
    }
}

/// L9, where a leftover named in `allowed` (a profile's `allow.descendants`)
/// fails nothing but is named in the detail.
fn judge_l9(runs: &[ScenarioRun], allowed: &[String]) -> CheckResult {
    let all = observed(runs).collect::<Vec<_>>();
    if all.iter().any(|(_, o)| o.coverage == Coverage::None) {
        return result("all", "L9", Verdict::NotExercised, "descendant tracking wasn't enabled for this run");
    }
    // On Windows accept ASCII case differences in the executable name.
    let is_allowed =
        |p: &&ProcInfo| allowed.iter().any(|a| *a == p.name || cfg!(windows) && a.eq_ignore_ascii_case(&p.name));
    let leftovers = |keep: bool| {
        all.iter()
            .filter(|(_, o)| !o.killed)
            .filter_map(|(name, o)| {
                let list: Vec<String> =
                    o.leftovers.iter().filter(|p| is_allowed(p) == keep).map(ProcInfo::to_string).collect();
                (!list.is_empty()).then(|| (name, list.join(", ")))
            })
            .collect::<Vec<_>>()
    };
    let failures: Vec<String> = leftovers(false)
        .into_iter()
        .map(|(name, list)| format!("in {name}, still running after the server exited: {list}"))
        .collect();
    // A leak seen in one scenario stands even if another's search failed,
    // or found processes that may not be the server's.
    if failures.is_empty()
        && let Some((name, o)) = all.iter().find(|(_, o)| o.scan_error.is_some())
    {
        let why = o.scan_error.as_deref().unwrap_or("");
        return result("all", "L9", Verdict::Error, format!("in {name}, the process search failed: {why}"));
    }
    if failures.is_empty()
        && let Some((name, u, list)) = all.iter().filter(|(_, o)| !o.killed).find_map(|(name, o)| {
            let u = o.unconfirmed.as_ref()?;
            let list: Vec<String> = u.processes.iter().filter(|p| !is_allowed(p)).map(ProcInfo::to_string).collect();
            (!list.is_empty()).then(|| (name, u, list.join(", ")))
        })
    {
        let detail = format!(
            "inconclusive: in {name}, still running after the server exited, but found only through a parent link \
             lspcheck couldn't confirm ({}): {list}",
            u.why
        );
        return result("all", "L9", Verdict::Error, detail);
    }
    if failures.is_empty() && !all.is_empty() && all.iter().all(|(_, o)| o.killed) {
        return result(
            "all",
            "L9",
            Verdict::NotExercised,
            "lspcheck had to stop the server in every scenario, so its cleanup wasn't tested",
        );
    }
    let mut notes = Vec::new();
    let permitted: Vec<String> = leftovers(true).into_iter().map(|(name, list)| format!("in {name}, {list}")).collect();
    if !permitted.is_empty() {
        notes.push(format!("allowed by the profile to outlive the server: {}", permitted.join("; ")));
    }
    if all.iter().any(|(_, o)| o.coverage == Coverage::GroupOnly) {
        notes.push(
            "searched the server's process group and its members' descendants only; a descendant that called setsid \
             wouldn't be seen here once its parent had exited"
                .into(),
        );
    }
    let mut detail = notes.join("; ");
    let not_stopped: Vec<String> = all.iter().flat_map(|(_, o)| &o.not_stopped).map(ProcInfo::to_string).collect();
    if !not_stopped.is_empty() {
        detail = format!(
            "{detail}{}still running at the last cleanup scan: {}",
            if detail.is_empty() { "" } else { "; " },
            not_stopped.join(", ")
        );
    }
    let mut r = cross("L9", runs, failures, &detail, false);
    if r.verdict == Verdict::Fail && !detail.is_empty() {
        r.detail = format!("{}; {detail}", r.detail);
    }
    r
}

/// What K2 judges in a message, if anything: its role (`result` or
/// `params`), the method, and the type the meta-model gives it.
fn k2_subject<'m>(o: &'m Observations, index: usize, m: &'m Message) -> Option<K2Subject<'m>> {
    let model = metamodel::model();
    match &m.kind {
        // L4 judges shutdown's result; one bug shouldn't fail two checks.
        Kind::Response { outcome: Outcome::Result(result), .. } => {
            let method = o.answered_methods.get(&index).filter(|m| m.as_str() != "shutdown")?;
            let ty = model.result(method)?;
            Some(K2Subject { role: K2Role::Result, method, ty, value: Some(result) })
        }
        Kind::Request { method, .. } | Kind::Notification { method } => {
            let request = matches!(m.kind, Kind::Request { .. });
            let ty = model.server_params(method, request)?;
            let role = if request { K2Role::Request } else { K2Role::Notification };
            Some(K2Subject { role, method, ty, value: m.value.get("params") })
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum K2Role {
    Result,
    Request,
    Notification,
}

struct K2Subject<'m> {
    role: K2Role,
    method: &'m str,
    ty: &'static metamodel::Type,
    /// `None` when absent, which only params may be.
    value: Option<&'m Value>,
}

/// How many violations K2's detail names.
const K2_NAMED: usize = 5;

/// Why K2 didn't judge a message; lspcheck's limits, never a failure.
enum Unjudged {
    TooLarge,
    RunBudget,
}

/// K2's coverage and verdict rules: `docs/design.md#capabilities-and-robustness`.
fn judge_k2(runs: &[ScenarioRun]) -> CheckResult {
    judge_k2_within(runs, metamodel::RUN_BUDGET)
}

/// [`judge_k2`], validating at most `run_budget` steps in all.
fn judge_k2_within(runs: &[ScenarioRun], run_budget: usize) -> CheckResult {
    let subjects: Vec<(&'static str, Duration, K2Subject)> = observed(runs)
        .flat_map(|(name, o)| {
            o.messages.iter().enumerate().filter_map(move |(i, (at, m))| Some((name, *at, k2_subject(o, i, m)?)))
        })
        .collect();
    let judged =
        metamodel::on_validation_stack(|| {
            let mut left = run_budget;
            subjects
                .iter()
                .map(|(_, _, s)| {
                    let root = if s.role == K2Role::Result { "result" } else { "params" };
                    let Some(value) = s.value else { return Ok(metamodel::missing(s.ty, root)) };
                    let budget = metamodel::NODE_BUDGET.min(left);
                    if budget == 0 {
                        return Err(Unjudged::RunBudget);
                    }
                    let (found, spent) = metamodel::validate_spending(s.ty, value, root, budget);
                    left -= spent;
                    found.map_err(|TooLarge| {
                        if budget < metamodel::NODE_BUDGET { Unjudged::RunBudget } else { Unjudged::TooLarge }
                    })
                })
                .collect::<Vec<_>>()
        });
    let judged = match judged {
        Ok(judged) => judged,
        Err(e) => return result("all", "K2", Verdict::Error, format!("lspcheck couldn't start validating: {e}")),
    };
    let (mut count, mut named, mut too_large, mut over_run) = (0, Vec::new(), 0, 0);
    let mut validated = [0usize; 3];
    let mut causes = BTreeSet::new();
    for ((name, at, s), found) in subjects.iter().zip(judged) {
        let found = match found {
            Ok(found) => found,
            Err(Unjudged::TooLarge) => {
                too_large += 1;
                continue;
            }
            Err(Unjudged::RunBudget) => {
                over_run += 1;
                continue;
            }
        };
        validated[s.role as usize] += 1;
        if found.is_empty() {
            continue;
        }
        count += found.count;
        // k2_subject only admits methods from the vendored model. A path,
        // array index or value within the message can be server-controlled.
        let role = match s.role {
            K2Role::Result => "result",
            K2Role::Request => "request",
            K2Role::Notification => "notification",
        };
        causes.insert(format!("{role}:{}", s.method));
        let what = match s.role {
            K2Role::Result => format!("the result of {}", s.method),
            K2Role::Request => format!("the server's {} request", s.method),
            K2Role::Notification => format!("a {} notification", s.method),
        };
        // The same violation in the same kind of message is named once.
        for v in &found.first {
            let violation = format!("{what}: {v}");
            if named.len() < K2_NAMED && !named.iter().any(|(_, n)| *n == violation) {
                named.push((format!("in {name} at {} ms", at.as_millis()), violation));
            }
        }
    }
    let mut unjudged = String::new();
    if too_large > 0 {
        unjudged += &format!(
            "; {too_large} message(s) not judged, too large to validate within {} steps",
            metamodel::NODE_BUDGET
        );
    }
    if over_run > 0 {
        unjudged += &format!("; {over_run} message(s) not judged, after validating took the run's {run_budget} steps");
    }
    if count > 0 {
        let named: Vec<String> = named.into_iter().map(|(at, v)| format!("{at}, {v}")).collect();
        let more = count - named.len();
        let tail = if more > 0 { format!("; {more} more, repeating these or not named") } else { String::new() };
        let mut r = result("all", "K2", Verdict::Fail, format!("{count} violation(s): {}{tail}", named.join("; ")));
        r.causes = causes;
        return r;
    }
    let [results, requests, notifications] = validated;
    let detail = format!(
        "{results} result(s), {requests} server request(s) and {notifications} notification(s) were of their types{unjudged}"
    );
    let r = unless_unreadable(runs, cross("K2", runs, Vec::new(), &detail, true));
    if r.verdict == Verdict::Pass && results + requests + notifications == 0 {
        return result(
            "all",
            "K2",
            Verdict::NotExercised,
            format!("the server sent no result, request or notification the meta-model gives a type{unjudged}"),
        );
    }
    r
}

fn describe_outcome(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Result(v) => format!("result {}", session::preview(v.to_string().as_bytes())),
        Outcome::Error { code: Some(code), message, .. } => {
            format!("error {code}{}", message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default())
        }
        Outcome::Error { error, .. } => format!("an error without an integer code: {error}"),
        Outcome::Malformed(why) => format!("a malformed response that {why}"),
    }
}

fn describe_call_error(e: &CallError, timeout: Duration) -> String {
    match e {
        CallError::Wait(WaitError::Timeout) => {
            format!("no response within {} s", seconds(timeout))
        }
        other => other.to_string(),
    }
}

/// Initialize params for a client with common capabilities.
pub fn initialize_params(root: &Path) -> Value {
    let uri = file_uri(root);
    json!({
        "processId": std::process::id(),
        "clientInfo": {"name": "lspcheck", "version": env!("CARGO_PKG_VERSION")},
        "locale": "en",
        "rootPath": root.to_string_lossy(),
        "rootUri": uri,
        "workspaceFolders": [{"uri": uri, "name": "workspace"}],
        "trace": "off",
        "capabilities": {
            "general": {"positionEncodings": OFFERED_ENCODINGS},
            "workspace": {
                "configuration": true,
                "workspaceFolders": true,
                "applyEdit": false,
                "didChangeConfiguration": {"dynamicRegistration": false},
                "symbol": {"dynamicRegistration": false}
            },
            "window": {"workDoneProgress": true, "showMessage": {}, "showDocument": {"support": false}},
            "textDocument": {
                "synchronization": {"dynamicRegistration": false, "didSave": true, "willSave": false, "willSaveWaitUntil": false},
                "hover": {"contentFormat": ["markdown", "plaintext"]},
                "definition": {"linkSupport": false},
                "references": {},
                "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                "completion": {"completionItem": {"snippetSupport": false}},
                "publishDiagnostics": {"relatedInformation": true, "versionSupport": true}
            }
        }
    })
}

/// Applies a profile's capability changes to one set of lspcheck's client
/// capabilities: removes each dot-separated `path`, leaving the object that
/// held it, then merges `patch` over what remains.
pub fn profile_capabilities(caps: &mut Value, remove: &[String], patch: Option<&Value>) {
    fn remove_path(at: &mut Value, path: &str) {
        match path.split_once('.') {
            Some((head, rest)) => {
                if let Some(next) = at.get_mut(head) {
                    remove_path(next, rest);
                }
            }
            None => {
                if let Some(entries) = at.as_object_mut() {
                    entries.remove(path);
                }
            }
        }
    }
    for path in remove {
        remove_path(caps, path);
    }
    if let Some(patch) = patch {
        merge_patch(caps, patch);
    }
}

/// Merges `patch` into `target` as an RFC 7386 JSON Merge Patch: objects
/// merge key by key, and anything else in `patch` replaces what `target` has.
/// A profile's patch comes from TOML, which has no null, so nothing is deleted.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(entries) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let Value::Object(target) = target else { unreachable!() };
    for (key, value) in entries {
        merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
    }
}

/// The client capabilities each scenario's initialize starts from, before a
/// profile changes them, with the scenarios that send each set.
pub fn client_capability_sets() -> Vec<(Vec<&'static str>, Value)> {
    // The capabilities don't depend on the workspace, only the URIs do.
    let root = Path::new("/workspace");
    let own = |names: &[&str]| SCENARIOS.iter().map(|s| s.name).filter(|n| names.contains(n)).collect();
    let others = SCENARIOS.iter().map(|s| s.name).filter(|n| !["documents", "capabilities", MUTATION].contains(n));
    [
        (others.collect(), initialize_params(root)),
        (own(&["documents"]), documents_initialize_params(root)),
        (own(&["capabilities", MUTATION]), capabilities_initialize_params(root)),
    ]
    .into_iter()
    .map(|(names, params)| (names, params["capabilities"].clone()))
    .collect()
}

/// The files in a workspace, as (relative name, bytes) pairs, for the
/// workspace line of a transcript: those at its top, and the profile's
/// `names` (relative, with `/` separators) wherever they are.
fn workspace_files(root: &Path, names: &[String]) -> Vec<(String, Vec<u8>)> {
    let mut files = std::collections::BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Ok(text) = std::fs::read(&path)
            {
                files.insert(entry.file_name().to_string_lossy().into_owned(), text);
            }
        }
    }
    for name in names {
        let path: PathBuf =
            std::iter::once(root.as_os_str()).chain(name.split('/').map(std::ffi::OsStr::new)).collect();
        if let Ok(text) = std::fs::read(&path) {
            files.insert(name.clone(), text);
        }
    }
    files.into_iter().collect()
}

/// A duration in seconds for a message: whole seconds as before, a fraction
/// only for a profile's sub-second timeout.
fn seconds(d: Duration) -> String {
    if d.subsec_nanos() == 0 { d.as_secs().to_string() } else { d.as_secs_f64().to_string() }
}

/// The canonical form of `path`, in a form that makes a usable URI. `None`
/// if there is none.
fn real_path(path: &Path) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    #[cfg(windows)]
    let real = PathBuf::from(without_verbatim_prefix(real.to_str()?)?);
    Some(real)
}

/// The ordinary form of a verbatim drive path, the form Windows
/// canonicalizes to: `C:\x` for `\\?\C:\x`. `None` for any other path, such
/// as a network share's.
#[cfg(any(windows, test))]
fn without_verbatim_prefix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\?\")?;
    matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()).then_some(rest)
}

/// A `file:` URI for an absolute path, percent-encoding all but unreserved bytes.
pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !text.starts_with('/') {
        out.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) || (b == b':' && out.len() <= 10) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An initialize result whose capabilities are `caps`.
    fn initialize_reply(caps: Value) -> Message {
        Message::classify(json!({"jsonrpc": "2.0", "id": 1, "result": {"capabilities": caps}}))
    }

    fn offer(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn l2_judges_against_the_offer_sent() {
        let utf8 = initialize_reply(json!({"positionEncoding": "utf-8"}));
        let (verdict, detail) = judge_l2(&utf8, &offer(&["utf-16"]));
        assert_eq!(verdict, Verdict::Fail);
        assert_eq!(detail, r#"positionEncoding "utf-8" is not one of the offered ["utf-16"]"#);
        let default = offered_encodings(&initialize_params(Path::new("/workspace")));
        assert_eq!(default, offer(&OFFERED_ENCODINGS));
        assert_eq!(judge_l2(&utf8, &default), (Verdict::Pass, String::new()));
        // An offer that isn't an array of strings offers nothing.
        assert!(offered_encodings(&json!({"capabilities": {"general": {"positionEncodings": "utf-8"}}})).is_empty());
        assert!(
            offered_encodings(&json!({"capabilities": {"general": {"positionEncodings": ["utf-8", 7]}}})).is_empty()
        );
        assert_eq!(judge_l2(&utf8, &[]).0, Verdict::Fail);
    }

    #[test]
    fn l2_accepts_utf16_left_out_of_the_offer() {
        let utf16 = initialize_reply(json!({"positionEncoding": "utf-16"}));
        let (verdict, detail) = judge_l2(&utf16, &offer(&["utf-8"]));
        assert_eq!(verdict, Verdict::Pass);
        assert!(detail.contains(r#"wasn't in the offer ["utf-8"]"#), "{detail}");
        assert!(detail.contains("clients always support UTF-16"), "{detail}");
        assert_eq!(judge_l2(&utf16, &offer(&OFFERED_ENCODINGS)), (Verdict::Pass, String::new()));
    }

    #[test]
    fn negotiated_encoding_refuses_one_the_offer_lacks() {
        let reply = |encoding: &str| initialize_reply(json!({"positionEncoding": encoding}));
        let why = negotiated_encoding(&reply("utf-8"), &offer(&["utf-16"])).unwrap_err();
        assert!(why.contains("which lspcheck didn't offer (see L2)"), "{why}");
        assert_eq!(negotiated_encoding(&reply("utf-8"), &offer(&["utf-8"])), Ok(Encoding::Utf8));
        assert_eq!(negotiated_encoding(&reply("utf-16"), &offer(&["utf-8"])), Ok(Encoding::Utf16));
        assert_eq!(negotiated_encoding(&initialize_reply(json!({})), &[]), Ok(Encoding::Utf16));
        // An offered name lspcheck can't count in isn't judged.
        let why = negotiated_encoding(&reply("utf-7"), &offer(&["utf-7"])).unwrap_err();
        assert!(why.starts_with("not judged"), "{why}");
    }

    #[test]
    fn l2_names_an_offer_other_than_lspchecks() {
        let utf16 = initialize_reply(json!({"positionEncoding": "utf-16"}));
        assert_eq!(judge_l2(&utf16, &offer(&["utf-16"])), (Verdict::Pass, r#"the profile offered ["utf-16"]"#.into()));
        let none = initialize_reply(json!({}));
        assert_eq!(judge_l2(&none, &[]), (Verdict::Pass, "the profile offered []".into()));
    }

    /// The capabilities of `scenario`'s initialize under the profile's `patch`.
    fn merged(scenario: &str, patch: Value) -> Value {
        let (_, mut caps) = client_capability_sets().into_iter().find(|(names, _)| names.contains(&scenario)).unwrap();
        merge_patch(&mut caps, &patch);
        caps
    }

    #[test]
    fn merge_patch_profile_scalar_replaces_base() {
        let caps =
            merged("lifecycle", json!({"textDocument": {"completion": {"completionItem": {"snippetSupport": true}}}}));
        assert_eq!(caps["textDocument"]["completion"], json!({"completionItem": {"snippetSupport": true}}));
        // A scalar replaces an object, and an object a scalar.
        let mut target = json!({"a": {"b": 1}, "c": 2});
        merge_patch(&mut target, &json!({"a": 3, "c": {"d": 4}}));
        assert_eq!(target, json!({"a": 3, "c": {"d": 4}}));
    }

    #[test]
    fn merge_patch_arrays_replace_whole() {
        let caps = merged(
            "capabilities",
            json!({"general": {"positionEncodings": ["utf-16"]}, "textDocument": {"semanticTokens": {"tokenTypes": ["type"]}}}),
        );
        assert_eq!(caps["general"]["positionEncodings"], json!(["utf-16"]));
        assert_eq!(caps["textDocument"]["semanticTokens"]["tokenTypes"], json!(["type"]));
        assert_eq!(caps["textDocument"]["semanticTokens"]["formats"], json!(["relative"]));
    }

    #[test]
    fn merge_patch_objects_keep_siblings() {
        let caps = merged("lifecycle", json!({"window": {"workDoneProgress": false}}));
        assert_eq!(
            caps["window"],
            json!({"workDoneProgress": false, "showMessage": {}, "showDocument": {"support": false}})
        );
    }

    #[test]
    fn profile_capabilities_remove_only_named_keys() {
        let mut caps = json!({
            "workspace": {"workspaceFolders": true, "configuration": true},
            "textDocument": {"hover": {"contentFormat": ["markdown"]}, "completion": {}},
        });
        profile_capabilities(&mut caps, &["textDocument.hover.contentFormat".into()], None);
        assert_eq!(caps["textDocument"]["hover"], json!({}));
        assert_eq!(caps["textDocument"]["completion"], json!({}));
        assert_eq!(caps["workspace"], json!({"workspaceFolders": true, "configuration": true}));
        // A path absent from this set changes nothing.
        let before = caps.clone();
        profile_capabilities(&mut caps, &["textDocument.moniker".into()], None);
        assert_eq!(caps, before);
    }

    #[test]
    fn profile_capabilities_remove_then_merge_the_profiles_value() {
        let mut caps = json!({
            "textDocument": {"moniker": {}, "hover": {"contentFormat": ["markdown"]}},
        });
        profile_capabilities(
            &mut caps,
            &["textDocument.hover".into()],
            Some(&json!({"textDocument": {"hover": {"dynamicRegistration": true}}})),
        );
        // Merging alone would have kept contentFormat.
        assert_eq!(caps["textDocument"]["hover"], json!({"dynamicRegistration": true}));
        assert_eq!(caps["textDocument"]["moniker"], json!({}));
    }

    #[test]
    fn profile_capabilities_removing_the_offer_leaves_only_utf16_lawful() {
        let (_, mut caps) = client_capability_sets().into_iter().next().unwrap();
        profile_capabilities(&mut caps, &["general.positionEncodings".into()], None);
        let params = json!({"capabilities": caps});
        assert!(offered_encodings(&params).is_empty());
        let utf8 = initialize_reply(json!({"positionEncoding": "utf-8"}));
        let (verdict, detail) = judge_l2(&utf8, &offered_encodings(&params));
        assert_eq!(verdict, Verdict::Fail);
        assert_eq!(detail, r#"positionEncoding "utf-8" is not one of the offered []"#);
        let utf16 = initialize_reply(json!({"positionEncoding": "utf-16"}));
        assert_eq!(judge_l2(&utf16, &offered_encodings(&params)).0, Verdict::Pass);
    }

    #[test]
    fn scenario_additions_survive_where_profile_is_silent() {
        let patch = json!({"textDocument": {"hover": {"contentFormat": ["plaintext"]}}});
        for scenario in ["capabilities", MUTATION] {
            let caps = merged(scenario, patch.clone());
            assert_eq!(caps["textDocument"]["callHierarchy"], json!({}));
            assert_eq!(caps["textDocument"]["hover"]["contentFormat"], json!(["plaintext"]));
        }
        assert_eq!(merged("documents", patch.clone())["textDocument"]["inlayHint"], json!({}));
        assert!(merged("lifecycle", patch)["textDocument"].get("inlayHint").is_none());
    }

    /// A failure about replies that never arrived, settled: it names only
    /// requests whose waits lspcheck read in full, the first and how many
    /// more (M2) or each (R4), since one whose wait it didn't may have been
    /// answered unseen.
    #[test]
    fn settling_an_absent_failure_names_only_waits_lspcheck_read_in_full() {
        let failure = |labels: &[&str]| CheckResult {
            absent_at: (1..=labels.len() as u64)
                .map(|n| (Duration::from_secs(n), Duration::from_secs(n + 1)))
                .collect(),
            absent_detail: Some(AbsentDetail::first(
                labels.iter().map(|label| (*label).to_string()).collect(),
                " got no response within 2 s (--timeout)".into(),
            )),
            ..result("mutation", "M2", Verdict::Fail, "as reported")
        };
        // A window that began at an odd second is one lspcheck may have
        // missed a reply in.
        let missed = |from: Duration, _: Duration| (from.as_secs() % 2 == 1).then(|| "a frame was skipped".to_string());
        let labels = [
            "textDocument/hover in case 0",
            "textDocument/selectionRange in case 3",
            "textDocument/documentSymbol in case 3",
            "textDocument/foldingRange in case 3",
        ];
        // Some windows incomplete: still a failure, naming the first one read
        // in full, then the other one read in full, and counting the two that
        // may have hidden a reply.
        let mut r = failure(&labels);
        r.settle_absent(missed);
        assert_eq!(r.verdict, Verdict::Fail);
        assert_eq!(
            r.detail,
            "textDocument/selectionRange in case 3 got no response within 2 s (--timeout) and 1 more; \
             2 others may have been answered unseen, because a frame was skipped"
        );
        // Only one window read in full: no "and N more".
        let mut r = failure(&labels[..2]);
        r.settle_absent(missed);
        assert_eq!(
            r.detail,
            "textDocument/selectionRange in case 3 got no response within 2 s (--timeout); \
             1 other may have been answered unseen, because a frame was skipped"
        );
        // Listing each request read in full, as R4 does, with what follows
        // kept at the end.
        let each = ["0", "-1", "2147483647", "-2147483648"].map(String::from).to_vec();
        let mut r = CheckResult {
            absent_detail: Some(AbsentDetail::all(
                each,
                "delivered request id(s) ".into(),
                " got no response with the exact id".into(),
                "id(s) ".into(),
                "; the server exited".into(),
            )),
            ..failure(&labels)
        };
        r.settle_absent(missed);
        assert_eq!(
            r.detail,
            "delivered request id(s) -1, -2147483648 got no response with the exact id; \
             id(s) 0, 2147483647 may have been answered unseen, because a frame was skipped; the server exited"
        );
        // Without a label for each window, as for checks that don't label
        // them, the detail as reported stands.
        for absent_detail in [None, Some(AbsentDetail::first(vec!["one label".into()], String::new()))] {
            let mut r = CheckResult { absent_detail, ..failure(&labels) };
            r.settle_absent(missed);
            assert_eq!((r.verdict, r.detail.as_str()), (Verdict::Fail, "as reported"));
        }
        // Every window read in full: the detail as reported stands.
        let mut r = failure(&labels);
        r.settle_absent(|_, _| None);
        assert_eq!(r.verdict, Verdict::Fail);
        assert_eq!(r.detail, "as reported");
        // Every window may have hidden a reply: an error, as before.
        let mut r = failure(&labels);
        r.settle_absent(|_, _| Some("a frame was skipped".into()));
        assert_eq!(r.verdict, Verdict::Error);
        assert_eq!(r.detail, "inconclusive, because a frame was skipped: as reported");
    }

    #[test]
    fn mutation_messages_use_exact_severity_in_the_mutation_window() {
        let ms = Duration::from_millis;
        let message = |method: &str, id: Option<u64>, params: Value| {
            let mut v = json!({"jsonrpc": "2.0", "method": method, "params": params});
            if let Some(id) = id {
                v["id"] = id.into();
            }
            Message::classify(v)
        };
        let show =
            |kind: Value, text: &str| message("window/showMessage", None, json!({"type": kind, "message": text}));
        let log = |kind: Value, text: &str| message("window/logMessage", None, json!({"type": kind, "message": text}));
        let long = "é".repeat(MESSAGE_CHARS + 1);
        let messages = vec![
            // Before the first change.
            (ms(5), show(1.into(), "early")),
            (ms(10), log(serde_json::from_str("2e0").unwrap(), "warning")),
            // Info and Log, malformed params, and a showMessage sent as a request.
            (ms(11), log(3.into(), "info")),
            (ms(12), log(4.into(), "log")),
            (ms(13), show("1".into(), "a string type")),
            (ms(14), message("window/showMessage", None, json!({"type": 1}))),
            (ms(15), message("window/showMessage", Some(7), json!({"type": 1, "message": "a request"}))),
            (
                ms(20),
                message(
                    "window/showMessageRequest",
                    Some(8),
                    serde_json::from_str(r#"{"type":1.0,"message":"asked"}"#).unwrap(),
                ),
            ),
            (ms(30), show(serde_json::from_str("1e0").unwrap(), &long)),
            (ms(40), log(1.into(), "fourth message")),
            (ms(50), log(2.into(), "shutdown")),
        ];
        let found = server_messages(&messages, ms(10)..ms(50), &[(ms(1), 0), (ms(20), 1)]);
        assert_eq!((found.errors, found.warnings), (3, 1));
        let first: Vec<(u64, &str, &str, &str)> =
            found.first.iter().map(|m| (m.case, m.kind, m.method.as_str(), m.message.as_str())).collect();
        let cut = format!("{}…", "é".repeat(200));
        assert_eq!(
            first,
            [
                (0, "warning", "window/logMessage", "warning"),
                (1, "error", "window/showMessageRequest", "asked"),
                (1, "error", "window/showMessage", cut.as_str())
            ]
        );
        assert_eq!(server_messages(&messages, ms(51)..ms(60), &[(ms(1), 0)]), ServerMessages::default());
    }

    #[test]
    fn mutation_no_case_starts_without_its_whole_budget_left() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-mutation.toml");
        let settings = profile::load(&fixture).unwrap().mutation.unwrap();
        let budget = settings.case_budget(Duration::from_secs(3));
        assert_eq!(budget, Duration::from_secs(77));
        let start = Instant::now();
        let run_deadline = start + Duration::from_millis(78_500);
        let case_deadline = mutation_case_deadline(start, run_deadline, budget).unwrap();
        assert_eq!(case_deadline, start + Duration::from_secs(77));
        assert!(mutation_case_deadline(start + Duration::from_secs(3), run_deadline, budget).is_none());
        let last_start = start + Duration::from_millis(1500);
        assert_eq!(mutation_case_deadline(last_start, run_deadline, budget), Some(run_deadline));
        assert!(mutation_case_deadline(last_start + Duration::from_nanos(1), run_deadline, budget).is_none());
        assert!(mutation_case_deadline(run_deadline + Duration::from_secs(1), run_deadline, budget).is_none());
    }

    #[test]
    fn mutation_startup_reserve_counts_all_profile_messages_on_the_wire() {
        for number in [1, i32::MAX] {
            let id = Id::int(number as i64);
            let params = json!({"capabilities": {}, "initializationOptions": {"data": "é\u{1}\n\""}});
            let settings = json!({"data": "😀\u{2}\n\\"});
            for configuration in [None, Some(&settings)] {
                let mut messages = vec![
                    json!({"jsonrpc": "2.0", "id": number, "method": "initialize", "params": params}),
                    json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
                ];
                if let Some(settings) = configuration {
                    messages.push(json!({"jsonrpc": "2.0", "method": "workspace/didChangeConfiguration", "params": {"settings": settings}}));
                }
                let expected = 1024
                    + messages
                        .iter()
                        .map(|message| {
                            let body = serde_json::to_vec(message).unwrap();
                            body.len() as u64 + format!("Content-Length: {}\r\n\r\n", body.len()).len() as u64
                        })
                        .sum::<u64>();
                assert_eq!(mutation_startup_bytes(&id, &params, configuration), expected);
            }
        }
    }

    #[cfg(unix)]
    fn mutation_test_config(script: &str) -> Config {
        Config {
            server: ServerCommand::new(&["sh".into(), "-c".into(), script.into()]),
            sentinel: None,
            request_timeout: Duration::from_secs(5),
            startup_timeout: Duration::from_secs(5),
            exit_timeout: Duration::from_secs(5),
            leftover_grace: Duration::from_millis(200),
            startup_settle: Duration::from_millis(300),
            large_document_mib: 1,
            max_body: 1024,
            max_output: 1024,
            transcripts: None,
            workspace: profile::Workspace::default(),
            initialization_options: None,
            client_capabilities: None,
            remove_capabilities: Vec::new(),
            configuration: None,
            allowed_descendants: Vec::new(),
            skip: Vec::new(),
            document: None,
            mutation: None,
            minimize: false,
        }
    }

    #[cfg(unix)]
    async fn mutation_test_ctx(cfg: &Config, max_output: usize) -> Ctx<'_> {
        mutation_test_ctx_with(cfg, Options { max_output, ..Options::default() }).await
    }

    #[cfg(unix)]
    async fn mutation_test_ctx_with(cfg: &Config, options: Options) -> Ctx<'_> {
        Ctx {
            s: Session::start(&cfg.server, options).await.unwrap(),
            cfg,
            root: PathBuf::new(),
            results: Vec::new(),
            scenario: MUTATION,
            j3_exercise: None,
            l2_encoding: None,
            initialize_tried: false,
            l2_unseen: None,
            withdrawable: Withdrawable::default(),
            k1_pending: None,
            mutation: None,
            isolate: None,
            offered: Vec::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cached_exit_and_an_aborted_write_do_not_count_towards_a_smaller_batch() {
        let cfg = mutation_test_config("exit 5");
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        let status = ctx.s.wait_exit(Instant::now() + cfg.exit_timeout).await.unwrap();
        assert_eq!(status.code(), Some(5));
        let mut asked = Vec::new();
        let batch = vec![Ask { method: "textDocument/hover", params: json!({}) }];
        let end = send_batch(&mut ctx, &mut asked, batch, Some(0), "case 0", None).await;
        ctx.s.finish(cfg.leftover_grace).await;
        assert_eq!(asked.len(), 1);
        assert!(matches!(end.lost, Some(Lost::Gone(_))));
        assert_eq!(end.written, 0);
        assert_eq!(end.exit, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unavailable_process_status_cannot_establish_a_premature_exit() {
        use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
        use nix::unistd::Pid;

        // Reap our own child first so the session gets ECHILD on inspection.
        let cfg = mutation_test_config("exit 0");
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        let pid = Pid::from_raw(ctx.s.pid());
        let deadline = Instant::now() + Duration::from_secs(10);
        while waitpid(pid, Some(WaitPidFlag::WNOHANG)).unwrap() == WaitStatus::StillAlive {
            assert!(Instant::now() < deadline, "child did not exit");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        exit_after_shutdown(&mut ctx, Some(String::new())).await;
        ctx.s.finish(Duration::from_millis(200)).await;
        assert_eq!(ctx.results.iter().map(|r| r.id).collect::<Vec<_>>(), ["L4", "L6"]);
        for r in ctx.results {
            assert_eq!(r.verdict, Verdict::Error, "{}", r.detail);
            assert!(r.causes.is_empty());
        }
    }

    #[cfg(unix)]
    fn recovery_test_config(mode: &str) -> Config {
        let script = r#"import json, sys
count = 0
pending = None
def reply(request, result):
    body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    method = request['method']
    if method == 'exit':
        break
    if method == 'lspcheck/release':
        reply(pending, [])
        continue
    count += 1
    if sys.argv[1] == 'bound' and count > 1:
        pending = request
        continue
    if sys.argv[1] == 'skip' and count == 3:
        body = json.dumps({'jsonrpc': '2.0', 'method': 'window/logMessage', 'params': {'type': 4, 'message': 'x' * 4096}}).encode()
        sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    invalid = (sys.argv[1] == 'retry' and count == 1) or (sys.argv[1] == 'invalid' and count == 3)
    reply(request, {'kind': 'full', 'items': None if invalid else []} if method == 'textDocument/diagnostic' else [])
"#;
        let mut cfg = mutation_test_config("exit 0");
        cfg.server = ServerCommand::new(&["python3".into(), "-I".into(), "-c".into(), script.into(), mode.into()]);
        cfg
    }

    #[cfg(unix)]
    fn recovery_test_docs() -> Vec<SeedDoc> {
        vec![SeedDoc {
            name: "seed.txt".into(),
            uri: "file:///seed.txt".into(),
            language_id: "plaintext".into(),
            clean: "f()".into(),
            current: "f()".into(),
            version: 1,
            version_at: Duration::ZERO,
        }]
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_drain_refreshes_stop_state_before_judging() {
        let script = r#"import json, os, sys
def send(value):
    body = json.dumps(value).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    if request['method'] == 'exit':
        break
    if request['method'] == 'lspcheck/emit':
        diagnostics = [] if sys.argv[2] == 'clean' else [{
            'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': 0, 'character': 1}},
            'severity': 1, 'message': 'lingering error'
        }]
        send({'jsonrpc': '2.0', 'method': 'textDocument/publishDiagnostics', 'params': {
            'uri': 'file:///seed.txt', 'version': 2, 'diagnostics': diagnostics
        }})
        continue
    assert request['method'] == 'lspcheck/stop'
    if sys.argv[1] == 'exit':
        break
    if sys.argv[1] == 'close':
        os.close(1)
    if sys.argv[1] == 'inspection':
        sys.stdout.buffer.write(b'x' * 4096)
        sys.stdout.buffer.flush()
    if sys.argv[1] == 'withheld':
        send({'jsonrpc': '2.0', 'id': 99, 'method': 'workspace/configuration', 'params': {'items': [{}]}})
"#;
        for (mode, clean, expected) in [
            ("exit", false, Verdict::Error),
            ("exit", true, Verdict::Error),
            ("close", false, Verdict::Error),
            ("inspection", false, Verdict::Error),
            ("withheld", false, Verdict::Error),
            ("active", false, Verdict::Fail),
            ("active", true, Verdict::Pass),
        ] {
            let mut cfg = mutation_test_config("exit 0");
            cfg.exit_timeout = Duration::ZERO;
            cfg.server = ServerCommand::new(&[
                "python3".into(),
                "-I".into(),
                "-c".into(),
                script.into(),
                mode.into(),
                if clean { "clean".into() } else { "error".into() },
            ]);
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            let mut docs = recovery_test_docs();
            docs[0].version = 2;
            let mut rec = Recovery { no_errors: true, ..Recovery::default() };
            rec.stable.push(Stable {
                doc: 0,
                probe: profile::Probe::PublishDiagnostics,
                label: "publishDiagnostics of seed.txt".into(),
                params: None,
                baseline: json!([]),
                baseline_window: None,
            });
            ctx.s.notify("lspcheck/emit", None).await.unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            assert!(matches!(ctx.s.recv(deadline).await, Recv::Message(m) if m.method() == Some(PUBLISH_DIAGNOSTICS)));
            ctx.s.notify("lspcheck/stop", None).await.unwrap();
            match mode {
                "exit" => {
                    assert!(ctx.s.wait_exit(deadline).await.is_some());
                    assert!(!ctx.s.stdout_closed());
                }
                "close" | "inspection" => {
                    ctx.s.drain(deadline).await;
                    assert!(ctx.s.stdout_closed());
                    assert!(ctx.s.is_alive());
                    assert_eq!(ctx.s.stopped_reading().is_some(), mode == "inspection");
                }
                "withheld" => {
                    ctx.s.cap_answers(ctx.s.bytes_written(), 0);
                    assert!(
                        matches!(ctx.s.recv(deadline).await, Recv::Message(m) if m.method() == Some("workspace/configuration"))
                    );
                    assert!(ctx.s.answer_withheld().is_some());
                }
                _ => {}
            }
            let restored = ctx.s.elapsed();
            let end = recover(&mut ctx, &mut rec, &docs, &mut Vec::new(), 1, (Duration::ZERO, restored)).await;
            let stopped = batch_stopped(&end);
            judge_m3(&mut ctx, &rec, stopped.as_deref(), end.capped.as_deref());
            assert_eq!(ctx.results.last().unwrap().verdict, expected, "{mode}: {}", ctx.results.last().unwrap().detail);
            assert_eq!(stopped.is_some(), expected == Verdict::Error, "{mode}");
            if expected == Verdict::Error {
                assert!(matches!(&rec.cases[0].outcomes[0], ProbeEnd::Unseen(_)), "{mode}");
            }
            if expected == Verdict::Error {
                rec.cases.insert(
                    0,
                    CaseRecovery {
                        case: 0,
                        window: (Duration::ZERO, Duration::ZERO),
                        outcomes: vec![ProbeEnd::Failed {
                            detail: "case 0: an earlier completed recovery failed".into(),
                            from: Duration::ZERO,
                            to: Duration::ZERO,
                        }],
                    },
                );
                judge_m3(&mut ctx, &rec, stopped.as_deref(), end.capped.as_deref());
                assert_eq!(ctx.results.last().unwrap().verdict, Verdict::Fail, "{mode}");
                assert!(ctx.results.last().unwrap().detail.starts_with("case 0:"));
            }
            if ctx.s.is_alive() {
                ctx.s.notify("exit", None).await.unwrap();
                assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
            }
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_recheck_reports_only_surviving_failures() {
        let cfg = mutation_test_config("exit 0");
        let mut ctx = mutation_test_ctx(&cfg, 4096).await;
        let mut rec = Recovery { expect: Expect::Baseline, ..Recovery::default() };
        for probe in [profile::Probe::DocumentSymbol, profile::Probe::FoldingRange] {
            rec.stable.push(Stable {
                doc: 0,
                probe,
                label: format!("{} of seed.txt", probe.name()),
                params: Some(json!({"textDocument": {"uri": "file:///seed.txt"}})),
                baseline: json!([]),
                baseline_window: None,
            });
        }
        rec.cases.push(CaseRecovery {
            case: 0,
            window: (Duration::ZERO, Duration::from_secs(6)),
            outcomes: vec![
                ProbeEnd::Failed {
                    detail: "case 0: document symbols differ".into(),
                    from: Duration::from_secs(1),
                    to: Duration::from_secs(2),
                },
                ProbeEnd::Failed {
                    detail: "case 0: folding ranges differ".into(),
                    from: Duration::from_secs(4),
                    to: Duration::from_secs(5),
                },
            ],
        });
        judge_m3(&mut ctx, &rec, None, None);
        let m3 = ctx.results.pop().unwrap();
        assert_eq!(m3.verdict, Verdict::Fail);
        assert_eq!(m3.detail, "case 0: document symbols differ; and 1 more");
        let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
        for (lost, expected) in [
            (vec![], Some("case 0: document symbols differ; and 1 more")),
            (vec![(2, 3)], Some("case 0: folding ranges differ")),
            (vec![(5, 6)], Some("case 0: document symbols differ")),
            (vec![(2, 3), (5, 6)], None),
        ] {
            finish.lost = lost
                .into_iter()
                .map(|(from, to)| {
                    (Duration::from_secs(from), Duration::from_secs(to), "an unfinished frame was lost".into())
                })
                .collect();
            let mut rechecked = m3.clone();
            rechecked.recheck(&finish);
            match expected {
                Some(detail) => {
                    assert_eq!(rechecked.verdict, Verdict::Fail);
                    assert_eq!(rechecked.detail, detail);
                }
                None => {
                    assert_eq!(rechecked.verdict, Verdict::Error);
                    assert!(rechecked.detail.contains("an unfinished frame was lost"));
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn pushed_baselines_held_only_to_no_errors_need_only_agree_there_is_no_error() {
        // Two publishes labelled with version 1 before the first mutation,
        // the first with a Warning or an Error the second lacks. Held only to
        // no_errors, a Warning leaves the baseline usable, and an Error
        // contradicts no_errors; with expect, they must be equal.
        let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}});
        let cfg = mutation_test_config("exit 0");
        for (severity, expect, stable, contradicted) in [
            (2, Expect::Observe, true, false),
            (1, Expect::Observe, true, true),
            (2, Expect::Baseline, false, false),
            (1, Expect::Baseline, false, false),
        ] {
            let mut ctx = mutation_test_ctx(&cfg, 4096).await;
            let docs = recovery_test_docs();
            for (at, diagnostics) in [(0, json!([{"range": range, "severity": severity}])), (1, json!([]))] {
                let n = message::notification(
                    PUBLISH_DIAGNOSTICS,
                    Some(json!({"uri": docs[0].uri, "version": 1, "diagnostics": diagnostics})),
                );
                ctx.s
                    .messages
                    .push((Duration::from_secs(at), Message::parse(&serde_json::to_vec(&n).unwrap()).unwrap()));
            }
            let mut rec = Recovery { expect, no_errors: true, pushes_pending: true, ..Recovery::default() };
            rec.before_first_mutation(&ctx.s, &docs, Duration::from_secs(2));
            let case = format!("severity {severity}, {expect:?}");
            assert_eq!(rec.stable.len(), usize::from(stable), "{case}: {:?}", rec.unused);
            assert_eq!(rec.no_errors, !contradicted, "{case}");
            match &rec.contradicted {
                Some(why) => assert!(
                    contradicted
                        && why.ends_with("in a publishDiagnostics labelled with version 1 before the first mutation"),
                    "{case}: {why}"
                ),
                None => assert!(!contradicted, "{case}"),
            }
            if !stable {
                assert_eq!(
                    rec.unused,
                    ["publishDiagnostics of seed.txt: the 2 publishDiagnostics labelled with version 1 before the \
                      first mutation differed"],
                    "{case}"
                );
            } else {
                // The publishes judged at the baseline aren't judged again as
                // if read after the first mutation.
                let push = rec.push_baseline(&rec.stable[0]).unwrap();
                assert_eq!(push.unstable(&ctx.s.messages, |_, _| None), None, "{case}");
            }
        }
    }

    #[test]
    fn a_pushed_baseline_holds_version_1_only_until_another_seed_changes() {
        let uri = "file:///w/a.lua";
        let publish = |at: u64, diagnostics: Value| {
            let n = message::notification(
                PUBLISH_DIAGNOSTICS,
                Some(json!({"uri": uri, "version": 1, "diagnostics": diagnostics})),
            );
            (Duration::from_secs(at), Message::parse(&serde_json::to_vec(&n).unwrap()).unwrap())
        };
        let error = json!([{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "severity": 1, "message": "b.lua is broken"}]);
        let stable = Stable {
            doc: 0,
            probe: profile::Probe::PublishDiagnostics,
            label: "publishDiagnostics of a.lua".into(),
            params: None,
            baseline: recovery::project(profile::Probe::PublishDiagnostics, &json!({"uri": uri, "diagnostics": []}))
                .unwrap(),
            baseline_window: Some((Duration::ZERO, Duration::from_secs(1))),
        };
        let mut rec = Recovery {
            expect: Expect::Baseline,
            uris: vec![uri.into(), "file:///w/b.lua".into()],
            ..Recovery::default()
        };
        // a.lua's own changes don't end its hold; b.lua's first does.
        rec.changing(0, Duration::from_secs(1));
        rec.changing(1, Duration::from_secs(3));
        rec.changing(1, Duration::from_secs(5));
        let push = rec.push_baseline(&stable).unwrap();
        assert_eq!(push.held_until, Some(Duration::from_secs(3)));
        // Read after b.lua's change began, a publish with b.lua's Error
        // isn't held to the baseline, nor is output missed then.
        let missed =
            |_: Duration, to: Duration| (to > Duration::from_secs(3)).then(|| "a frame was skipped".to_string());
        assert_eq!(push.unstable(&[publish(4, error.clone())], missed), None);
        // Read before, it is.
        let why = push.unstable(&[publish(2, error.clone())], |_, _| None).unwrap();
        assert!(why.contains("read after the first mutation differed from the baseline"), "{why}");
        // With no other seed changed, every later publish is held.
        rec.changed = vec![Some(Duration::from_secs(1))];
        let push = rec.push_baseline(&stable).unwrap();
        assert_eq!(push.held_until, None);
        assert!(push.unstable(&[publish(40, error)], |_, _| None).is_some());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_pushed_baseline_is_rechecked_after_judgment() {
        for (recovered, independent_failure) in [(false, false), (false, true), (true, false)] {
            let cfg = mutation_test_config("exit 0");
            let mut ctx = mutation_test_ctx(&cfg, 4096).await;
            let docs = recovery_test_docs();
            let publish = message::notification(
                PUBLISH_DIAGNOSTICS,
                Some(json!({"uri": docs[0].uri, "version": 1, "diagnostics": []})),
            );
            ctx.s.messages.push((Duration::ZERO, Message::parse(&serde_json::to_vec(&publish).unwrap()).unwrap()));
            let mut rec = Recovery { expect: Expect::Baseline, pushes_pending: true, ..Recovery::default() };
            rec.before_first_mutation(&ctx.s, &docs, Duration::from_secs(2));
            assert_eq!(rec.stable.len(), 1);
            if independent_failure {
                rec.stable.push(Stable {
                    doc: 0,
                    probe: profile::Probe::DocumentSymbol,
                    label: "textDocument/documentSymbol of seed.txt".into(),
                    params: Some(json!({"textDocument": {"uri": docs[0].uri}})),
                    baseline: json!([]),
                    baseline_window: None,
                });
            }
            for case in 0..2 {
                let window = (Duration::from_secs(4 + case * 2), Duration::from_secs(5 + case * 2));
                let mut outcomes = vec![if recovered {
                    ProbeEnd::Recovered { after: Duration::ZERO, terminal: false, since: None }
                } else {
                    rec.differs(0, case, "the last publish", &json!([{"severity": 2}]), window, Ok(()), "read in full")
                }];
                if independent_failure {
                    outcomes.push(rec.differs(
                        1,
                        case,
                        "the terminal answer",
                        &json!([{}]),
                        window,
                        Ok(()),
                        "read in full",
                    ));
                }
                rec.cases.push(CaseRecovery { case, window, outcomes });
            }
            judge_m3(&mut ctx, &rec, None, None);
            let m3 = ctx.results.pop().unwrap();
            assert_eq!(m3.verdict, if recovered { Verdict::Pass } else { Verdict::Fail });
            let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
            // A frame skipped after the first mutation may have been a
            // publish labelled with version 1, as one skipped before may have.
            for (from, why) in [
                (Duration::from_millis(2001), "a later frame was skipped"),
                (Duration::from_secs(1), "a baseline publish was skipped"),
            ] {
                finish.lost = vec![(from, Duration::from_secs(3), why.into())];
                let mut m3 = m3.clone();
                m3.recheck(&finish);
                assert_eq!(m3.verdict, if independent_failure { Verdict::Fail } else { Verdict::Error }, "{why}");
                if !independent_failure {
                    assert!(m3.detail.contains(why), "{}", m3.detail);
                } else {
                    assert!(m3.detail.starts_with("case 0: textDocument/documentSymbol of seed.txt"), "{}", m3.detail);
                    assert!(m3.detail.ends_with("; and 1 more"), "{}", m3.detail);
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_recovery_decided_by_a_publish_read_before_the_restoration_needs_nothing_missed_since() {
        // Another seed's change at 3 s ends the baseline's hold, so output
        // missed from 4 s to 4.5 s, before the restoration at 5 s, is outside
        // the baseline's windows and the recovery window. A recovery decided
        // by a publish read at 3.5 s rests on it: the missed output may have
        // been a later publish. One decided after the restoration doesn't.
        for since in [None, Some(Duration::from_millis(3500))] {
            let cfg = mutation_test_config("exit 0");
            let mut ctx = mutation_test_ctx(&cfg, 4096).await;
            let docs = recovery_test_docs();
            let publish = message::notification(
                PUBLISH_DIAGNOSTICS,
                Some(json!({"uri": docs[0].uri, "version": 1, "diagnostics": []})),
            );
            ctx.s.messages.push((Duration::ZERO, Message::parse(&serde_json::to_vec(&publish).unwrap()).unwrap()));
            let mut rec = Recovery { expect: Expect::Baseline, pushes_pending: true, ..Recovery::default() };
            rec.before_first_mutation(&ctx.s, &docs, Duration::from_secs(2));
            assert_eq!(rec.stable.len(), 1);
            rec.changed = vec![None, Some(Duration::from_secs(3))];
            let window = (Duration::from_secs(5), Duration::from_secs(6));
            let outcomes = vec![ProbeEnd::Recovered { after: Duration::ZERO, terminal: false, since }];
            rec.cases.push(CaseRecovery { case: 0, window, outcomes });
            judge_m3(&mut ctx, &rec, None, None);
            let mut m3 = ctx.results.pop().unwrap();
            assert_eq!(m3.verdict, Verdict::Pass, "{since:?}");
            let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
            finish.lost = vec![(Duration::from_secs(4), Duration::from_millis(4500), "a frame was skipped".into())];
            m3.recheck(&finish);
            if since.is_some() {
                assert_eq!(m3.verdict, Verdict::Error);
                assert!(m3.detail.contains("a frame was skipped"), "{}", m3.detail);
            } else {
                assert_eq!(m3.verdict, Verdict::Pass, "{}", m3.detail);
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_pushed_baseline_is_held_to_publishes_read_after_judgment() {
        // A publish labelled with version 1 read only after M3 was judged,
        // with a Warning the baseline lacks, turns what rested on that
        // baseline into an error; an independent failure stands.
        for (recovered, independent_failure) in [(false, false), (false, true), (true, false)] {
            let cfg = mutation_test_config("exit 0");
            let mut ctx = mutation_test_ctx(&cfg, 4096).await;
            let docs = recovery_test_docs();
            let publish = |diagnostics: Value| {
                let n = message::notification(
                    PUBLISH_DIAGNOSTICS,
                    Some(json!({"uri": docs[0].uri, "version": 1, "diagnostics": diagnostics})),
                );
                Message::parse(&serde_json::to_vec(&n).unwrap()).unwrap()
            };
            ctx.s.messages.push((Duration::ZERO, publish(json!([]))));
            let mut rec = Recovery { expect: Expect::Baseline, pushes_pending: true, ..Recovery::default() };
            rec.before_first_mutation(&ctx.s, &docs, Duration::from_secs(2));
            assert_eq!(rec.stable.len(), 1);
            if independent_failure {
                rec.stable.push(Stable {
                    doc: 0,
                    probe: profile::Probe::DocumentSymbol,
                    label: "textDocument/documentSymbol of seed.txt".into(),
                    params: Some(json!({"textDocument": {"uri": docs[0].uri}})),
                    baseline: json!([]),
                    baseline_window: None,
                });
            }
            let window = (Duration::from_secs(4), Duration::from_secs(5));
            let mut outcomes = vec![if recovered {
                ProbeEnd::Recovered { after: Duration::ZERO, terminal: false, since: None }
            } else {
                rec.differs(0, 0, "the last publish", &json!([{"severity": 2}]), window, Ok(()), "read in full")
            }];
            if independent_failure {
                outcomes.push(rec.differs(1, 0, "the terminal answer", &json!([{}]), window, Ok(()), "read in full"));
            }
            rec.cases.push(CaseRecovery { case: 0, window, outcomes });
            judge_m3(&mut ctx, &rec, None, None);
            let mut m3 = ctx.results.pop().unwrap();
            assert_eq!(m3.verdict, if recovered { Verdict::Pass } else { Verdict::Fail });
            let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
            let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}});
            finish.messages.push((Duration::from_secs(6), publish(json!([{"range": range, "severity": 2}]))));
            m3.recheck(&finish);
            if independent_failure {
                assert_eq!(m3.verdict, Verdict::Fail);
                assert!(m3.detail.starts_with("case 0: textDocument/documentSymbol of seed.txt"), "{}", m3.detail);
            } else {
                assert_eq!(m3.verdict, Verdict::Error);
                assert!(
                    m3.detail.starts_with(
                        "inconclusive, because publishDiagnostics of seed.txt: a publishDiagnostics labelled with \
                         version 1 read after the first mutation differed from the baseline"
                    ),
                    "{}",
                    m3.detail
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_baseline_retries_malformed_pull_diagnostics() {
        let cfg = recovery_test_config("retry");
        let mut ctx = mutation_test_ctx(&cfg, 4096).await;
        let mut rec = Recovery::default();
        let mut asked = Vec::new();
        let end = take_baseline(
            &mut ctx,
            &mut rec,
            &json!({"diagnosticProvider": {"interFileDependencies": false, "workspaceDiagnostics": false}}),
            &recovery_test_docs(),
            &[profile::Probe::Diagnostic],
            Encoding::Utf16,
            &mut asked,
            Duration::from_secs(5),
        )
        .await;
        assert!(end.lost.is_none() && end.capped.is_none());
        assert_eq!(asked.len(), 3);
        assert_eq!(rec.stable.len(), 1);
        assert_eq!(rec.stable[0].baseline, json!([]));
        ctx.s.notify("exit", None).await.unwrap();
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_malformed_pull_evidence_is_an_error_even_if_a_later_poll_recovers() {
        let cfg = recovery_test_config("invalid");
        let mut ctx = mutation_test_ctx(&cfg, 4096).await;
        let mut rec = Recovery { no_errors: true, timeout: Duration::from_secs(3), ..Recovery::default() };
        let docs = recovery_test_docs();
        let mut asked = Vec::new();
        take_baseline(
            &mut ctx,
            &mut rec,
            &json!({"diagnosticProvider": {"interFileDependencies": false, "workspaceDiagnostics": false}}),
            &docs,
            &[profile::Probe::Diagnostic],
            Encoding::Utf16,
            &mut asked,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(rec.stable.len(), 1);
        let restored = ctx.s.elapsed();
        recover(&mut ctx, &mut rec, &docs, &mut asked, 0, (restored, restored)).await;
        assert!(matches!(&rec.cases[0].outcomes[0], ProbeEnd::Unseen(why) if why.contains("malformed")));
        judge_m3(&mut ctx, &rec, None, None);
        assert_eq!(ctx.results.iter().find(|r| r.id == "M3").unwrap().verdict, Verdict::Error);
        ctx.s.notify("exit", None).await.unwrap();
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_seen_with_a_frame_skipped_in_its_window_is_an_error() {
        // The first poll's answer recovers, but a frame lspcheck skipped for
        // its size came before it: it might have said otherwise.
        let cfg = recovery_test_config("skip");
        let mut ctx =
            mutation_test_ctx_with(&cfg, Options { max_output: 1 << 20, max_body: 1024, ..Options::default() }).await;
        let mut rec = Recovery { expect: Expect::Baseline, timeout: Duration::from_secs(3), ..Recovery::default() };
        let docs = recovery_test_docs();
        let mut asked = Vec::new();
        take_baseline(
            &mut ctx,
            &mut rec,
            &json!({"documentSymbolProvider": true}),
            &docs,
            &[profile::Probe::DocumentSymbol],
            Encoding::Utf16,
            &mut asked,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(rec.stable.len(), 1);
        let restored = ctx.s.elapsed();
        recover(&mut ctx, &mut rec, &docs, &mut asked, 0, (restored, restored)).await;
        assert!(matches!(rec.cases[0].outcomes[0], ProbeEnd::Recovered { terminal: false, .. }));
        judge_m3(&mut ctx, &rec, None, None);
        let m3 = ctx.results.iter().find(|r| r.id == "M3").unwrap();
        assert_eq!(m3.verdict, Verdict::Error);
        assert!(m3.detail.starts_with("nothing failed, but lspcheck may have missed evidence in a recovery window"));
        ctx.s.notify("exit", None).await.unwrap();
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn recovery_baseline_caps_waits_and_excludes_late_samples() {
        let cfg = recovery_test_config("bound");
        let mut ctx = mutation_test_ctx(&cfg, 4096).await;
        let mut rec = Recovery::default();
        let mut asked = Vec::new();
        let timeout = Duration::from_secs(2);
        let end = take_baseline(
            &mut ctx,
            &mut rec,
            &json!({"documentSymbolProvider": true}),
            &recovery_test_docs(),
            &[profile::Probe::DocumentSymbol],
            Encoding::Utf16,
            &mut asked,
            timeout,
        )
        .await;
        assert!(end.lost.is_none() && end.capped.is_none());
        assert_eq!(asked.len(), 2);
        let deadline = asked[0].deadline_at;
        let last = asked.last_mut().unwrap();
        assert_eq!(last.deadline_at, deadline);
        assert!(rec.stable.is_empty());
        assert!(rec.unused[0].contains("before settle_timeout ended"));
        ctx.s.notify("lspcheck/release", None).await.unwrap();
        ctx.s.wait_response(&last.id, Instant::now() + cfg.request_timeout).await.unwrap();
        assert!(ctx.s.answered_at(&last.id).unwrap() > last.deadline_at);
        settle_step_request(&ctx.s, last, false, Some(ctx.s.elapsed()), true);
        assert_eq!(last.outcome, StepOutcome::Unanswered);
        ctx.s.notify("exit", None).await.unwrap();
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_early_initialize_exit_records_its_stop_reason() {
        let mut cfg = mutation_test_config("exit 0");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-mutation.toml");
        cfg.mutation = profile::load(&fixture).unwrap().mutation;
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        mutation_scenario(&mut ctx).await;
        let summary = ctx.mutation.as_ref().unwrap();
        assert_eq!(summary.cases_run, 0);
        let stopped = summary.stopped.as_deref().unwrap();
        assert!(stopped.starts_with("initialize didn't succeed: "), "{stopped}");
        for id in ["M1", "M2"] {
            let result = ctx.results.iter().find(|r| r.id == id).unwrap();
            assert_eq!(result.verdict, Verdict::Error);
            assert_eq!(result.detail, stopped);
        }
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_early_seed_errors_record_their_stop_reasons() {
        let script = r#"import json, sys
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    if request['method'] == 'exit':
        break
    if 'id' not in request:
        continue
    result = {'capabilities': {'textDocumentSync': {'openClose': True, 'change': 2}}} if request['method'] == 'initialize' else None
    body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': result}).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
"#;
        for (text, expected) in [
            (None, "couldn't read main.lua in the workspace: "),
            (Some(vec![0xff]), "main.lua in the workspace isn't UTF-8 text"),
            (Some(vec![b'x'; 65 * 1024]), "main.lua in the workspace grew past mutation.max_document_kib"),
        ] {
            let mut cfg = mutation_test_config("exit 0");
            cfg.server = ServerCommand::new(&["python3".into(), "-I".into(), "-c".into(), script.into()]);
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-mutation.toml");
            cfg.mutation = profile::load(&fixture).unwrap().mutation;
            let workspace = tempfile::tempdir().unwrap();
            if let Some(text) = text {
                std::fs::write(workspace.path().join("main.lua"), text).unwrap();
            }
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            ctx.root = workspace.path().to_path_buf();
            mutation_scenario(&mut ctx).await;
            let summary = ctx.mutation.as_ref().unwrap();
            assert_eq!(summary.cases_run, 0);
            let stopped = summary.stopped.as_deref().unwrap();
            assert!(stopped.starts_with(expected), "{stopped}");
            for id in ["M1", "M2"] {
                let result = ctx.results.iter().find(|r| r.id == id).unwrap();
                assert_eq!(result.verdict, Verdict::Error);
                assert_eq!(result.detail, stopped);
            }
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_startup_over_cap_sends_nothing() {
        let mut cfg = mutation_test_config("cat >/dev/null");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standin-mutation.toml");
        cfg.mutation = profile::load(&fixture).unwrap().mutation;
        cfg.initialization_options = Some(json!({"payload": "\u{1}".repeat(6 * 1024 * 1024)}));
        cfg.configuration = Some(json!({"payload": "\u{1}".repeat(6 * 1024 * 1024)}));
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        mutation_scenario(&mut ctx).await;
        assert_eq!(ctx.s.bytes_written(), 0);
        for id in ["M1", "M2"] {
            assert_eq!(ctx.results.iter().find(|r| r.id == id).unwrap().verdict, Verdict::Error);
        }
        let stopped = ctx.mutation.as_ref().unwrap().stopped.as_ref().unwrap();
        assert!(stopped.starts_with("the profile's initializationOptions and settings would write "), "{stopped}");
        assert!(stopped.ends_with("past the scenario's cap of 64 MiB"), "{stopped}");
        let finish = ctx.s.finish(Duration::from_millis(200)).await;
        assert!(!finish.transcript.iter().any(|event| matches!(event.kind, session::EventKind::Sent(_))));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_failed_write_with_closed_output_is_gone_while_the_server_lives() {
        let mut cfg = mutation_test_config("exec 0<&- 1>&-; sleep 30");
        cfg.exit_timeout = Duration::ZERO;
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
        assert!(ctx.s.stdout_closed());
        assert!(ctx.s.is_alive());
        // A process another test is starting right now holds a copy of the
        // pipe's read end until it runs its program; until then writes succeed.
        let limit = Instant::now() + Duration::from_secs(30);
        let error = loop {
            match ctx.s.notify("textDocument/didChange", Some(json!({}))).await {
                Err(error) => break error,
                Ok(()) => assert!(Instant::now() < limit, "the server's stdin stayed open"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert!(matches!(lost_after_write(&mut ctx, "didChange", &error).await,
            Lost::Gone(why) if why == "the server closed its output"));
        assert!(ctx.s.is_alive());
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    /// The extended checks' evidence when no seed document was opened.
    #[cfg(unix)]
    fn unopened() -> Extended {
        Extended::new(Encoding::Utf16, std::iter::empty())
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_exit_before_shutdown_is_judged_at_both_first_change_boundaries() {
        for (first_change, expected) in [(None, Verdict::Error), (Some(Duration::ZERO), Verdict::Fail)] {
            let cfg = mutation_test_config("exit 0");
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
            let summary = MutationSummary {
                seed: 1,
                format: 1,
                cases: 1,
                cases_run: 1,
                first_change,
                ..MutationSummary::default()
            };
            leave_mutation(&mut ctx, summary, 1, None, &[], None, &mut unopened(), &Recovery::default()).await;
            assert_eq!(ctx.results.iter().find(|r| r.id == "M1").unwrap().verdict, expected);
            assert_eq!(ctx.results.iter().find(|r| r.id == "M2").unwrap().verdict, Verdict::NotExercised);
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_shutdown_reconciles_recorded_loss_with_exit_and_eof() {
        for script in ["exit 0", "exec 0<&- 1>&-; sleep 30"] {
            for (first_change, expected) in [(None, Verdict::Error), (Some(Duration::ZERO), Verdict::Fail)] {
                let mut cfg = mutation_test_config(script);
                cfg.exit_timeout = Duration::ZERO;
                let mut ctx = mutation_test_ctx(&cfg, 1024).await;
                ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
                assert!(ctx.s.stdout_closed());
                if script == "exit 0" {
                    assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
                } else {
                    assert!(ctx.s.is_alive());
                }
                let summary = MutationSummary {
                    seed: 1,
                    format: 1,
                    cases: 1,
                    cases_run: 1,
                    first_change,
                    ..MutationSummary::default()
                };
                let lost = Some((Lost::Undelivered("failed write".into()), "restoring case 0".into()));
                leave_mutation(&mut ctx, summary, 1, lost, &[], None, &mut unopened(), &Recovery::default()).await;
                let m1 = ctx.results.iter().find(|r| r.id == "M1").unwrap();
                assert_eq!(m1.verdict, expected, "{}", m1.detail);
                if first_change.is_some() {
                    assert!(m1.detail.ends_with("during restoring case 0"), "{}", m1.detail);
                }
                let stopped = ctx.mutation.as_ref().unwrap().stopped.as_deref().unwrap();
                assert!(stopped.starts_with("the server "), "{stopped}");
                assert!(stopped.ends_with("during restoring case 0"), "{stopped}");
                ctx.s.finish(Duration::from_millis(200)).await;
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_shutdown_inspection_stop_overrides_every_recorded_loss() {
        for lost in [None, Some(Lost::Gone("exit".into())), Some(Lost::Undelivered("failed write".into()))] {
            let cfg = mutation_test_config("printf 'xxxxxxxxxxxxxxxx'; exit 0");
            let mut ctx = mutation_test_ctx(&cfg, 1).await;
            ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
            assert!(ctx.s.stopped_reading().is_some());
            assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
            let place = if lost.is_some() { "case 0, step 1" } else { "the cases and their restorations" };
            let summary = MutationSummary {
                seed: 1,
                format: 1,
                cases: 1,
                cases_run: 1,
                first_change: Some(Duration::ZERO),
                ..MutationSummary::default()
            };
            let lost = lost.map(|how| (how, place.into()));
            leave_mutation(&mut ctx, summary, 1, lost, &[], None, &mut unopened(), &Recovery::default()).await;
            let m1 = ctx.results.iter().find(|r| r.id == "M1").unwrap();
            assert_eq!(m1.verdict, Verdict::Error, "{}", m1.detail);
            assert!(
                m1.detail.contains(&format!("stopped reading the server's output during {place}")),
                "{}",
                m1.detail
            );
            let stopped = ctx.mutation.as_ref().unwrap().stopped.as_deref().unwrap();
            assert!(stopped.ends_with(&format!("during {place}")), "{stopped}");
            assert!(!stopped.starts_with("exit") && !stopped.starts_with("failed write"), "{stopped}");
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_exit_after_a_withheld_answer_isnt_m1s_failure() {
        let request = message::request(&Id::int(1), "workspace/configuration", Some(json!({"items": [{}]})));
        let request = String::from_utf8(frame(&request)).unwrap();
        // An exit seen only after the answer was withheld is an error; one
        // seen before it (recorded as lost) stays a failure.
        for (seen_before, expected) in [(false, Verdict::Error), (true, Verdict::Fail)] {
            let cfg = mutation_test_config(&format!("printf '%s' '{request}'; exit 0"));
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            ctx.s.cap_answers(MUTATION_BYTES, MUTATION_BYTES);
            ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
            assert!(ctx.s.answer_withheld().is_some());
            assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
            let lost = seen_before.then(|| (Lost::Gone("the server exited with status 0".into()), "case 0".into()));
            let summary = MutationSummary {
                seed: 1,
                format: 1,
                cases: 1,
                cases_run: 1,
                first_change: Some(Duration::ZERO),
                ..MutationSummary::default()
            };
            leave_mutation(&mut ctx, summary, 1, lost, &[], None, &mut unopened(), &Recovery::default()).await;
            let m1 = ctx.results.iter().find(|r| r.id == "M1").unwrap();
            assert_eq!(m1.verdict, expected, "{}", m1.detail);
            if !seen_before {
                assert!(m1.detail.contains("after lspcheck had left one of its requests unanswered"), "{}", m1.detail);
            }
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_withholding_is_reported_before_judging_only() {
        let script = r#"import json, sys
stage = sys.argv[1]
def send(value):
    body = json.dumps(value).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    method = request['method']
    if method == 'exit':
        sys.exit(0)
    if method == stage:
        send({'jsonrpc': '2.0', 'id': 'configure', 'method': 'workspace/configuration',
              'params': {'items': [{}] * 600}})
    send({'jsonrpc': '2.0', 'id': request['id'], 'result': None})
"#;
        for (stage, expected) in [("textDocument/hover", Verdict::Error), ("shutdown", Verdict::Pass)] {
            let mut cfg = mutation_test_config("exit 0");
            cfg.server = ServerCommand::new(&["python3".into(), "-I".into(), "-c".into(), script.into(), stage.into()]);
            let mut ctx = mutation_test_ctx(&cfg, 32 * 1024).await;
            ctx.s.cap_answers(MUTATION_BYTES, MUTATION_BYTES - 1024);
            let id = ctx.s.fresh_id();
            let at = ctx.s.elapsed();
            ctx.s.call_with_id(&id, "textDocument/hover", None, Duration::from_secs(5)).await.unwrap();
            let asked = [StepRequest {
                id,
                method: "textDocument/hover",
                params: Value::Null,
                case: Some(0),
                at,
                deadline_at: at + Duration::from_secs(5),
                outcome: StepOutcome::Answered(None),
            }];
            let summary = MutationSummary {
                seed: 1,
                format: 1,
                cases: 1,
                cases_run: 1,
                first_change: Some(at),
                ..MutationSummary::default()
            };
            leave_mutation(&mut ctx, summary, 1, None, &asked, None, &mut unopened(), &Recovery::default()).await;
            let withheld = ctx.s.answer_withheld().is_some();
            let finish = ctx.s.finish(Duration::from_millis(200)).await;
            for id in ["M1", "M2"] {
                let result = ctx.results.iter().find(|r| r.id == id).unwrap();
                assert_eq!(result.verdict, expected, "{id}: {}", result.detail);
            }
            let stopped = &ctx.mutation.as_ref().unwrap().stopped;
            if stage == "textDocument/hover" {
                assert!(stopped.as_deref().unwrap().contains("workspace/configuration request unanswered"));
            } else {
                assert!(stopped.is_none());
            }
            assert!(withheld);
            assert!(finish.transcript.iter().any(|e| matches!(&e.kind,
                session::EventKind::Note(why) if why.contains("workspace/configuration request unanswered"))));
            assert!(finish.transcript.iter().any(|e| matches!(&e.kind,
                session::EventKind::Sent(bytes) if String::from_utf8_lossy(bytes).contains("\"method\":\"exit\""))));
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_withholding_during_write_loss_is_ordered() {
        let request = message::request(&Id::int(1), "workspace/configuration", Some(json!({"items": [{}]})));
        let request = String::from_utf8(frame(&request)).unwrap();
        for (ending, expected) in [("exec 0<&- 1>&-; sleep 30", Verdict::Error), ("exit 0", Verdict::Fail)] {
            let cfg = mutation_test_config(&format!("printf '%s' '{request}'; {ending}"));
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            ctx.s.cap_answers(MUTATION_BYTES, MUTATION_BYTES);
            ctx.s.close_stdin();
            let error = ctx.s.notify("textDocument/didChange", Some(json!({}))).await.unwrap_err();
            assert!(ctx.s.answer_withheld().is_none());
            let how = lost_after_write(&mut ctx, "didChange", &error).await;
            let withheld = ctx.s.answer_withheld().is_some();
            let after_withheld = matches!(how, Lost::AfterWithheld(_));
            let gone = matches!(how, Lost::Gone(_));
            let summary = MutationSummary {
                seed: 1,
                format: 1,
                cases: 1,
                cases_run: 1,
                first_change: Some(Duration::ZERO),
                ..MutationSummary::default()
            };
            leave_mutation(
                &mut ctx,
                summary,
                1,
                Some((how, "case 0".into())),
                &[],
                None,
                &mut unopened(),
                &Recovery::default(),
            )
            .await;
            let m1 = ctx.results.iter().find(|r| r.id == "M1").unwrap();
            ctx.s.finish(Duration::from_millis(200)).await;
            assert!(withheld);
            assert_eq!(after_withheld, expected == Verdict::Error);
            assert_eq!(gone, expected == Verdict::Fail);
            assert_eq!(m1.verdict, expected, "{}", m1.detail);
        }
    }

    #[cfg(unix)]
    fn mutation_asked(id: Id, at: u64, method: &'static str, case: u64) -> MutationAsked {
        let label = format!("{method} in case {case}");
        MutationAsked { id, at: Duration::from_millis(at), method, label, case: Some(case) }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_k1_matches_ids_times_and_reports_in_request_order() {
        let unregistered = |asked| K1Pending::Mutation { asked, withdrawable: Withdrawable::default() };
        let cfg = mutation_test_config("exit 0");
        let ctx = mutation_test_ctx(&cfg, 1024).await;
        let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
        let mut asked: Vec<_> =
            (1..=7).map(|id| mutation_asked(Id::int(id), 10, "textDocument/hover", id as u64)).collect();
        asked.push(mutation_asked(Id::Str("8".into()), 10, "textDocument/hover", 8));
        // The method the detail has no room for.
        asked[3] = mutation_asked(Id::int(4), 10, "textDocument/completion", 4);
        finish.sent = asked.iter().map(|a| (a.at, a.id.clone())).collect();
        finish.messages = vec![
            (9, json!({"jsonrpc": "2.0", "id": 5, "error": {"code": -32601, "message": "early"}})),
            (20, json!({"jsonrpc": "2.0", "id": "7", "error": {"code": -32601, "message": "string id"}})),
            (20, json!({"jsonrpc": "2.0", "id": 8, "error": {"code": -32601, "message": "numeric id"}})),
            (20, json!({"jsonrpc": "2.0", "id": 99, "error": {"code": -32601, "message": "unasked"}})),
            (20, json!({"jsonrpc": "2.0", "id": 6, "result": null})),
            (20, json!({"jsonrpc": "2.0", "id": 6, "error": {"code": -32801, "message": "content modified"}})),
        ]
        .into_iter()
        .map(|(at, value)| (Duration::from_millis(at), Message::classify(value)))
        .collect();
        assert!(judge_k1(unregistered(asked.clone()), &finish).is_none());
        // Output missed only before the first request was sent leaves that
        // alone; missed after it, nothing passes on that output's absence.
        finish.lost = vec![(Duration::from_millis(2), Duration::from_millis(9), "skipped".into())];
        assert!(judge_k1(unregistered(asked.clone()), &finish).is_none());
        finish.lost = vec![(Duration::from_millis(2), Duration::from_millis(11), "skipped".into())];
        let Some((Judgement::Error(detail), _)) = judge_k1(unregistered(asked.clone()), &finish) else {
            panic!("output missed after mutation K1's requests must leave it inconclusive");
        };
        assert!(detail.starts_with("inconclusive, because skipped: a MethodNotFound for one of the 8"), "{detail}");
        // A request whose write failed part way asked nothing, so missed
        // output after it leaves K1 alone, and isn't counted.
        let unsent = mutation_asked(Id::int(9), 1, "textDocument/hover", 9);
        finish.lost = vec![(Duration::from_millis(2), Duration::from_millis(9), "skipped".into())];
        assert!(judge_k1(unregistered(vec![unsent.clone()]), &finish).is_none());
        let with_unsent: Vec<_> = asked.iter().cloned().chain([unsent]).collect();
        assert!(judge_k1(unregistered(with_unsent), &finish).is_none());
        finish.lost.clear();
        for (at, value) in [
            (20, json!({"jsonrpc": "2.0", "id": 4, "error": {"code": -32601, "message": "fourth"}})),
            (20, json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32601, "message": "third"}})),
            (10, json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32601, "message": "second"}})),
            (10, json!({"jsonrpc": "2.0", "id": 1.0, "error": {"code": -32601, "message": "first"}})),
            (30, json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "duplicate"}})),
        ] {
            finish.messages.push((Duration::from_millis(at), Message::classify(value)));
        }
        finish.messages.sort_by_key(|(at, _)| *at);
        let Some((Judgement::Fail(detail), evidence)) = judge_k1(unregistered(asked), &finish) else {
            panic!("observed MethodNotFound responses must fail mutation K1");
        };
        assert_eq!(
            detail,
            "MethodNotFound (-32601) for 4 advertised request(s) about the mutated documents: \
            textDocument/hover in case 1, textDocument/hover in case 2, textDocument/hover in case 3; and 1 more"
        );
        assert_eq!(Vec::from_iter(evidence.not_found), ["textDocument/completion", "textDocument/hover"]);
        assert!(evidence.judged.is_empty(), "the mutation sample isn't coverage");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn k1_excuses_registration_activity_for_the_method_or_missed_output_and_judges_nothing_by_it() {
        let cfg = mutation_test_config("exit 0");
        let ctx = mutation_test_ctx(&cfg, 1024).await;
        let mut finish = ctx.s.finish(Duration::from_millis(200)).await;
        let ms = Duration::from_millis;
        let asked = vec![mutation_asked(Id::int(1), 10, "textDocument/semanticTokens/full", 1)];
        finish.sent = vec![(ms(10), Id::int(1))];
        let request = |method: &str, list: &str, entry: Value| {
            Message::classify(json!({"jsonrpc": "2.0", "id": "r", "method": method, "params": {list: [entry]}}))
        };
        let unregister = |id: &str, method: &str| {
            request("client/unregisterCapability", "unregisterations", json!({"id": id, "method": method}))
        };
        let register = |options: Value| {
            let entry = json!({"id": "x", "method": "textDocument/semanticTokens", "registerOptions": options});
            request("client/registerCapability", "registrations", entry)
        };
        let not_found =
            Message::classify(json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "no"}}));
        let tokens = "textDocument/semanticTokens";
        let dynamic = Withdrawable { since: ms(2), dynamic: HashSet::from(["textDocument/semanticTokens/full"]) };
        let mut judged = |before: Vec<(u64, Message)>, lost: &[(u64, u64)], withdrawable: &Withdrawable| {
            finish.messages = before.into_iter().map(|(at, m)| (ms(at), m)).collect();
            finish.messages.push((ms(20), not_found.clone()));
            finish.messages.sort_by_key(|(at, _)| *at);
            finish.lost = lost.iter().map(|&(from, to)| (ms(from), ms(to), "a frame was skipped".into())).collect();
            let pending = |asked| K1Pending::Mutation { asked, withdrawable: withdrawable.clone() };
            let (judgement, evidence) = judge_k1(pending(asked.clone()), &finish)?;
            // A cause exactly when it fails.
            assert_eq!(evidence.not_found.is_empty(), !matches!(judgement, Judgement::Fail(_)));
            Some(judgement)
        };
        let none = Withdrawable::default();
        // Any registration or unregistration for its registration method,
        // whatever its id or selector, judges nothing.
        for activity in [
            unregister("stale", tokens),
            register(json!({"documentSelector": [{"language": "rust"}]})),
            register(json!({"documentSelector": null})),
        ] {
            let Some(Judgement::NotExercised(detail)) = judged(vec![(5, activity)], &[], &none) else {
                panic!("an excused MethodNotFound alone judges nothing");
            };
            assert!(
                detail.starts_with(
                    "not judged, because the server had sent client/registerCapability or \
                     client/unregisterCapability for the method before answering MethodNotFound, so it may have \
                     withdrawn it: textDocument/semanticTokens/full (1 request(s))"
                ),
                "{detail}"
            );
        }
        // Output missed between the initialize answer and the MethodNotFound
        // judges nothing when the client let the server register it.
        let Some(Judgement::NotExercised(detail)) = judged(vec![], &[(3, 4)], &dynamic) else {
            panic!("a MethodNotFound after missed output judges nothing when the method could be registered");
        };
        assert!(
            detail.contains("between the initialize answer and the MethodNotFound (a frame was skipped)"),
            "{detail}"
        );
        // Otherwise it fails: activity for the request's own method or
        // another, or read only after the answer; missed output when the
        // client didn't let the server register it, or outside that window.
        for (before, lost, withdrawable) in [
            (vec![(5, unregister("t", "textDocument/semanticTokens/full"))], vec![], &dynamic),
            (vec![(5, unregister("t", "textDocument/foldingRange"))], vec![], &dynamic),
            (vec![(25, unregister("t", tokens))], vec![], &dynamic),
            (vec![], vec![(3, 4)], &none),
            (vec![], vec![(0, 1)], &dynamic),
            (vec![], vec![(25, 30)], &dynamic),
        ] {
            let judgement = judged(before, &lost, withdrawable);
            assert!(matches!(judgement, Some(Judgement::Fail(_))), "{lost:?} {withdrawable:?}: {judgement:?}");
        }
        // The capabilities scenario's K1 judges the same way.
        let sent = |withdrawable: &Withdrawable| K1Pending::Sent {
            asked: vec![K1Asked {
                method: "textDocument/semanticTokens/full",
                label: "textDocument/semanticTokens/full".into(),
                id: Some(Id::int(1)),
                outcome: capabilities::Outcome::Unanswered,
            }],
            notes: Vec::new(),
            withdrawable: withdrawable.clone(),
        };
        finish.messages = vec![(ms(5), register(json!({}))), (ms(20), not_found.clone())];
        finish.lost.clear();
        let excused = |judged| matches!(judged, Some((Judgement::NotExercised(_), e)) if e == Evidence::default());
        assert!(excused(judge_k1(sent(&none), &finish)));
        finish.messages = vec![(ms(20), not_found)];
        finish.lost = vec![(ms(3), ms(4), "a frame was skipped".into())];
        assert!(excused(judge_k1(sent(&dynamic), &finish)));
        let Some((Judgement::Fail(_), evidence)) = judge_k1(sent(&none), &finish) else {
            panic!("a MethodNotFound nothing excuses must fail");
        };
        assert_eq!(Vec::from_iter(evidence.not_found), ["textDocument/semanticTokens/full"]);
        assert_eq!(Vec::from_iter(evidence.judged), ["textDocument/semanticTokens/full"]);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn review_regression_mutation_k1_waits_for_the_final_stdout_drain() {
        let script = r#"import json, signal, sys
signal.signal(signal.SIGTERM, signal.SIG_IGN)
held = None
def send(value):
    body = json.dumps(value).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    if request['method'] == 'textDocument/hover':
        held = request['id']
    if 'id' in request:
        send({'jsonrpc': '2.0', 'id': request['id'], 'result': None})
send({'jsonrpc': '2.0', 'id': held, 'error': {'code': int(sys.argv[1]), 'message': 'late error'}})
"#;
        for ordinary_leave in [false, true] {
            for code in [codes::METHOD_NOT_FOUND, -32801] {
                let mut cfg = mutation_test_config("exit 0");
                cfg.exit_timeout = Duration::ZERO;
                cfg.server = ServerCommand::new(&[
                    "python3".into(),
                    "-I".into(),
                    "-c".into(),
                    script.into(),
                    code.to_string().into(),
                ]);
                let mut ctx = mutation_test_ctx(&cfg, 4096).await;
                let at = ctx.s.elapsed();
                let id = ctx.s.fresh_id();
                ctx.s.call_with_id(&id, "textDocument/hover", None, Duration::from_secs(5)).await.unwrap();
                let asked = [StepRequest {
                    id,
                    method: "textDocument/hover",
                    params: json!({"textDocument": {"uri": "file:///seed"}}),
                    case: Some(7),
                    at,
                    deadline_at: ctx.s.elapsed(),
                    outcome: StepOutcome::Answered(None),
                }];
                let mut ext = Extended::new(Encoding::Utf16, ["file:///seed".to_string()].into_iter());
                ext.opened_at = Some(at);
                if ordinary_leave {
                    leave_extended(&mut ctx, &mut ext, &asked).await;
                } else {
                    let summary = MutationSummary {
                        seed: 1,
                        format: 1,
                        cases: 1,
                        cases_run: 1,
                        first_change: Some(at),
                        ..MutationSummary::default()
                    };
                    leave_mutation(&mut ctx, summary, 1, None, &asked, None, &mut ext, &Recovery::default()).await;
                }
                assert!(!ctx.s.messages.iter().any(|(_, m)| k1_outcome(m) == capabilities::Outcome::Error(code)));
                let pending = ctx.k1_pending.take();
                let finish = ctx.s.finish(Duration::from_millis(200)).await;
                let pending = pending.expect("mutation K1 must retain its requests until cleanup");
                assert!(finish.messages.iter().any(|(_, m)| k1_outcome(m) == capabilities::Outcome::Error(code)));
                match judge_k1(pending, &finish) {
                    Some((Judgement::Fail(detail), evidence)) => {
                        assert_eq!(code, codes::METHOD_NOT_FOUND);
                        assert_eq!(Vec::from_iter(evidence.not_found), ["textDocument/hover"]);
                        assert!(
                            detail.contains(
                                "1 advertised request(s) about the mutated documents: textDocument/hover in case 7"
                            ),
                            "{detail}"
                        );
                    }
                    None => assert_ne!(code, codes::METHOD_NOT_FOUND),
                    _ => panic!("mutation K1 must contribute only an observed failure"),
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "current_thread")]
    async fn review_regression_mutation_failed_shutdown_write_extends_inspection_window() {
        let script = r#"import fcntl, json, signal, sys
fcntl.fcntl(sys.stdin.fileno(), fcntl.F_SETPIPE_SZ, 4096)
header = sys.stdin.buffer.readline()
length = int(header.split(b':')[1])
assert sys.stdin.buffer.readline() == b'\r\n'
request = json.loads(sys.stdin.buffer.read(length))
body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': None}).encode()
sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
sys.stdout.buffer.flush()
signal.pause()
"#;
        let mut cfg = mutation_test_config("exit 0");
        cfg.request_timeout = Duration::from_millis(200);
        cfg.server = ServerCommand::new(&["python3".into(), "-I".into(), "-c".into(), script.into()]);
        let mut ctx = mutation_test_ctx(&cfg, 4096).await;
        ctx.s.call("lspcheck/ready", None, Duration::from_secs(5)).await.unwrap();
        ctx.s.write_raw(&[b' '; 4096]).await.unwrap();
        let mut ext = Extended::new(Encoding::Utf16, ["file:///seed".to_string()].into_iter());
        ext.opened_at = Some(Duration::ZERO);
        let asked = [StepRequest {
            id: Id::int(100),
            method: SELECTION_RANGE,
            params: json!({"textDocument": {"uri": "file:///seed"}, "positions": []}),
            case: Some(0),
            at: Duration::ZERO,
            deadline_at: Duration::ZERO,
            outcome: StepOutcome::Unanswered,
        }];
        let summary = MutationSummary { seed: 1, format: 1, cases: 1, cases_run: 1, ..MutationSummary::default() };
        leave_mutation(&mut ctx, summary, 1, None, &asked, None, &mut ext, &Recovery::default()).await;
        let results = ctx.results;
        ctx.s.finish(Duration::from_millis(200)).await;
        for id in ["D1", "D2", "D6"] {
            let r = results.iter().find(|r| r.id == id).unwrap();
            assert_eq!(r.verdict, Verdict::Error, "{id}: {}", r.detail);
            assert!(r.detail.contains("couldn't finish its write"), "{}", r.detail);
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_shutdown_preserves_requests_settled_before_exit() {
        let cfg = mutation_test_config("exit 0");
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
        let asked = [StepRequest {
            id: Id::int(1),
            method: "textDocument/hover",
            params: Value::Null,
            case: Some(0),
            at: Duration::ZERO,
            deadline_at: Duration::from_secs(1),
            outcome: StepOutcome::Unanswered,
        }];
        let summary = MutationSummary {
            seed: 1,
            format: 1,
            cases: 1,
            cases_run: 1,
            first_change: Some(Duration::ZERO),
            ..MutationSummary::default()
        };
        leave_mutation(&mut ctx, summary, 1, None, &asked, None, &mut unopened(), &Recovery::default()).await;
        assert_eq!(ctx.results.iter().find(|r| r.id == "M1").unwrap().verdict, Verdict::Fail);
        assert_eq!(ctx.results.iter().find(|r| r.id == "M2").unwrap().verdict, Verdict::Fail);
        assert_eq!(asked[0].outcome, StepOutcome::Unanswered);
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_batch_timeouts_survive_a_handshaken_standin_exit() {
        let script = r#"import json, sys
while header := sys.stdin.buffer.readline():
    length = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(length))
    if request['method'] == 'lspcheck/exit':
        sys.exit(5)
    if request['method'] != 'lspcheck/ready':
        continue
    body = json.dumps({'jsonrpc': '2.0', 'id': request['id'], 'result': None}).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
"#;
        for observe_timeout in [false, true] {
            let mut cfg = mutation_test_config("exit 0");
            cfg.server = ServerCommand::new(&["python3".into(), "-I".into(), "-c".into(), script.into()]);
            let mut ctx = mutation_test_ctx(&cfg, 1024).await;
            let mut asked = Vec::new();
            for id in [1, 2] {
                let id = Id::int(id);
                let method = "textDocument/hover";
                ctx.s.begin_request(&id, method, Instant::now() + Duration::from_secs(5)).await.unwrap();
                let at = ctx.s.elapsed();
                let deadline_at = if asked.is_empty() { at } else { Duration::MAX };
                ctx.s.write_raw(&frame(&message::request(&id, method, Some(json!({}))))).await.unwrap();
                asked.push(StepRequest {
                    id,
                    method,
                    params: Value::Null,
                    case: Some(0),
                    at,
                    deadline_at,
                    outcome: StepOutcome::Unanswered,
                });
            }
            ctx.s.call("lspcheck/ready", None, Duration::from_secs(5)).await.unwrap();
            assert_eq!(ctx.s.wait_response(&asked[0].id, Instant::now()).await.unwrap_err(), WaitError::Timeout);
            let mut alive_at = None;
            if observe_timeout {
                assert_eq!(observe_mutation_batch(&mut ctx.s, &mut alive_at, None).await, (true, false));
                let at = alive_at.unwrap();
                assert!(at >= asked[0].deadline_at && at < asked[1].deadline_at);
            }
            ctx.s.notify("lspcheck/exit", None).await.unwrap();
            assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
            let (absorbed_all, server_gone) = observe_mutation_batch(&mut ctx.s, &mut alive_at, None).await;
            assert!(absorbed_all && server_gone);
            for request in &mut asked {
                settle_step_request(&ctx.s, request, server_gone, alive_at, absorbed_all);
            }
            assert_eq!(asked[0].outcome, if observe_timeout { StepOutcome::Unanswered } else { StepOutcome::Gone });
            assert_eq!(asked[1].outcome, StepOutcome::Gone);
            judge_m2(&mut ctx, &asked, None);
            let m2 = ctx.results.iter().find(|r| r.id == "M2").unwrap();
            assert_eq!(m2.verdict, if observe_timeout { Verdict::Fail } else { Verdict::NotExercised });
            if observe_timeout {
                assert_eq!(m2.absent_at, [(asked[0].at, asked[0].deadline_at)]);
            }
            ctx.s.finish(Duration::from_millis(200)).await;
        }
    }

    #[test]
    fn mutation_response_records_determine_step_outcomes() {
        let deadline = Duration::from_secs(1);
        let early = Duration::from_millis(500);
        let late = Duration::from_millis(1001);
        for (answer, server_gone, expected) in [
            (Some((early, None)), false, StepOutcome::Answered(None)),
            (Some((deadline, Some(-32801))), true, StepOutcome::Answered(Some(-32801))),
            (Some((late, None)), false, StepOutcome::Unanswered),
            (Some((late, Some(-32801))), true, StepOutcome::Unanswered),
            (None, false, StepOutcome::Unanswered),
            (None, true, StepOutcome::Gone),
        ] {
            assert_eq!(step_outcome(answer, deadline, server_gone, None, None, true), expected);
        }
        for alive_at in [deadline, late] {
            for absorbed_all in [false, true] {
                assert_eq!(
                    step_outcome(None, deadline, true, Some(alive_at), None, absorbed_all),
                    StepOutcome::Unanswered
                );
                assert_eq!(
                    step_outcome(Some((early, None)), deadline, true, Some(alive_at), None, absorbed_all),
                    StepOutcome::Answered(None)
                );
            }
        }
        assert_eq!(step_outcome(None, deadline, true, Some(early), None, true), StepOutcome::Gone);
        let stopped = Some((early, "output budget".to_owned()));
        assert_eq!(
            step_outcome(None, deadline, true, Some(late), stopped, true),
            StepOutcome::Uninspected("output budget".into())
        );
    }

    #[test]
    fn mutation_incomplete_absorption_cannot_establish_a_timeout() {
        let deadline = Duration::from_secs(1);
        let late = Duration::from_secs(2);
        for server_gone in [false, true] {
            for answer in [None, Some((late, None))] {
                assert_eq!(
                    step_outcome(answer, deadline, server_gone, None, None, false),
                    StepOutcome::Uninspected(
                        "lspcheck couldn't finish reading the server's output before judging the request".into()
                    )
                );
            }
            assert_eq!(
                step_outcome(Some((deadline, Some(-32801))), deadline, server_gone, None, None, false),
                StepOutcome::Answered(Some(-32801))
            );
        }
    }

    #[test]
    fn mutation_inspection_stops_affect_only_windows_they_overlap() {
        let deadline = Duration::from_secs(1);
        for at in [Duration::from_millis(500), deadline] {
            assert_eq!(
                step_outcome(None, deadline, false, None, Some((at, "output budget".into())), true),
                StepOutcome::Uninspected("output budget".into())
            );
        }
        assert_eq!(
            step_outcome(
                None,
                deadline,
                false,
                None,
                Some((Duration::from_millis(1001), "output budget".into())),
                true
            ),
            StepOutcome::Unanswered
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_absence_windows_end_at_each_request_deadline() {
        let cfg = mutation_test_config("exit 0");
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        let asked = [
            StepRequest {
                id: Id::int(1),
                method: "textDocument/hover",
                params: Value::Null,
                case: Some(0),
                at: Duration::from_millis(10),
                deadline_at: Duration::from_secs(1),
                outcome: StepOutcome::Unanswered,
            },
            StepRequest {
                id: Id::int(2),
                method: "textDocument/hover",
                params: Value::Null,
                case: Some(0),
                at: Duration::from_millis(20),
                deadline_at: Duration::from_secs(2),
                outcome: StepOutcome::Unanswered,
            },
        ];
        judge_m2(&mut ctx, &asked, None);
        let result = ctx.results.iter().find(|r| r.id == "M2").unwrap();
        assert_eq!(result.verdict, Verdict::Fail);
        assert_eq!(
            result.absent_at,
            [(Duration::from_millis(10), Duration::from_secs(1)), (Duration::from_millis(20), Duration::from_secs(2))]
        );
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_settlement_uses_the_reply_record_after_a_wait_timeout() {
        let id = Id::int(7);
        let reply = frame(&message::response(&id, Value::Null));
        let script = format!("read ignored; printf '%s' '{}'", String::from_utf8(reply).unwrap());
        let cfg = mutation_test_config(&script);
        let mut ctx = mutation_test_ctx(&cfg, 1024).await;
        ctx.s.begin_request(&id, "textDocument/hover", Instant::now() + Duration::from_secs(5)).await.unwrap();
        let at = ctx.s.elapsed();
        let mut request = StepRequest {
            id,
            method: "textDocument/hover",
            params: Value::Null,
            case: Some(0),
            at,
            deadline_at: at + Duration::from_secs(5),
            outcome: StepOutcome::Unanswered,
        };
        assert_eq!(ctx.s.wait_response(&request.id, Instant::now()).await.unwrap_err(), WaitError::Timeout);
        ctx.s.write_raw(b"go\n").await.unwrap();
        ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
        settle_step_request(&ctx.s, &mut request, true, None, true);
        assert_eq!(request.outcome, StepOutcome::Answered(None));
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[test]
    fn mutation_restoration_reserve_covers_each_prefix_even_when_the_plan_ends_clean() {
        let doc = |uri: &str, clean: &str| SeedDoc {
            name: uri.into(),
            uri: uri.into(),
            language_id: "plaintext".into(),
            clean: clean.into(),
            current: clean.into(),
            version: 1,
            version_at: Duration::ZERO,
        };
        let docs = [doc("file:///a", "a"), doc("file:///b", "😀"), doc("file:///c", "untouched")];
        let many_lines = "a(\n".repeat(10_000);
        let prefixes = [(0, many_lines.as_str(), 2), (0, "a(", 3), (0, "a", 4), (1, "😀(", 9), (1, "😀", 10)];
        for (encoding, end_character) in [(Encoding::Utf8, 5), (Encoding::Utf16, 3), (Encoding::Utf32, 2)] {
            for sync in [mutation::Sync::Full, mutation::Sync::Incremental] {
                let content = |text: &str, line: u32, character: u32| match sync {
                    mutation::Sync::Full => json!({"text": text}),
                    mutation::Sync::Incremental => json!({
                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": line, "character": character}},
                        "text": text,
                    }),
                };
                let a = json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
                    "textDocument": {"uri": "file:///a", "version": 3},
                    "contentChanges": [content("a", 10_000, 0)]
                }});
                let b = json!({"jsonrpc": "2.0", "method": "textDocument/didChange", "params": {
                    "textDocument": {"uri": "file:///b", "version": 10},
                    "contentChanges": [content("😀", 0, end_character)]
                }});
                let expected = frame(&a).len() as u64 + frame(&b).len() as u64 + 128;
                assert_eq!(restoration_reserve(&docs, prefixes.into_iter(), encoding, sync).unwrap(), expected);
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn mutation_write_failure_after_inspection_stops_is_inconclusive_even_on_exit() {
        let cfg = mutation_test_config("printf 'xxxxxxxxxxxxxxxx'; exit 0");
        let mut ctx = mutation_test_ctx(&cfg, 1).await;
        ctx.s.drain(Instant::now() + Duration::from_secs(5)).await;
        assert!(ctx.s.stopped_reading().is_some());
        assert!(ctx.s.wait_exit(Instant::now() + Duration::from_secs(5)).await.is_some());
        assert!(matches!(lost_after_write(&mut ctx, "didChange", &WriteError::Closed).await, Lost::Uninspected(_)));
        ctx.s.finish(Duration::from_millis(200)).await;
    }

    #[test]
    fn large_document_has_the_requested_size_and_bounded_lines() {
        let mib = 2;
        let bytes = mib * 1024 * 1024;
        let document = large_document(mib).unwrap();
        assert_eq!(document.len(), bytes);
        assert!(document.is_ascii());
        assert!(document.ends_with('\n'));
        let lines: Vec<&str> = document.strip_suffix('\n').unwrap().split('\n').collect();
        assert!(lines[..lines.len() - 1].iter().all(|line| line.len() == 79));
        assert_eq!(lines.last().unwrap().len(), bytes % 80 - 1);
    }

    #[test]
    fn j6_fails_on_a_delivered_request_left_unanswered_even_if_the_rest_couldnt_be_sent() {
        let lost = Id::Str("123456".into());
        let failure = |why: &str, stdin_closed| SendFailure { why: why.into(), stdin_closed };
        // The server exited on the first string id: that request was
        // delivered whole and never answered, and the last couldn't be
        // written. A failure, as when the last write landed first.
        let why = "lspcheck couldn't send the rest: the server's stdin is closed";
        let exited = failure(why, true);
        let J6Outcome::Absent(detail) = j6_outcome(3, std::slice::from_ref(&lost), true, Some(&exited), &[]) else {
            panic!("expected an absence");
        };
        assert!(detail.starts_with("1 of 3 concurrent requests delivered were not answered"), "{detail}");
        assert!(detail.contains(why), "{detail}");
        // Every delivered request answered, but one couldn't be sent: no
        // evidence about it, so an error.
        let J6Outcome::Error(detail) = j6_outcome(3, &[], false, Some(&exited), &[]) else {
            panic!("expected an error");
        };
        assert!(detail.ends_with("the 3 request(s) delivered before it were answered"), "{detail}");
        // Nothing delivered: the plain error.
        let first = "lspcheck couldn't send a request: timed out";
        assert_eq!(j6_outcome(0, &[], false, Some(&failure(first, false)), &[]), J6Outcome::Error(first.into()));
        // All four delivered and answered.
        assert_eq!(j6_outcome(4, &[], false, None, &[]), J6Outcome::Pass);
    }

    #[test]
    fn j6_is_an_error_when_a_write_times_out_after_some_were_delivered() {
        // The server stopped reading after three requests; the fourth write
        // used up the deadline, so the three replies weren't waited for (they
        // may have been read and not yet looked at). Not a failure, whatever
        // was missing when the waiting stopped.
        let timed_out = SendFailure { why: "lspcheck couldn't send the rest: timed out".into(), stdin_closed: false };
        let lost = [Id::Str("1".into()), Id::Str("lspcheck-2".into())];
        for missing in [&[][..], &lost[..]] {
            let J6Outcome::Error(detail) = j6_outcome(3, missing, false, Some(&timed_out), &[]) else {
                panic!("expected an error with {missing:?} missing");
            };
            assert!(
                detail.ends_with("the replies to the 3 request(s) delivered before it weren't waited for"),
                "{detail}"
            );
        }
    }

    #[test]
    fn file_uris_encode_reserved_bytes() {
        assert_eq!(file_uri(Path::new("/tmp/a b/é")), "file:///tmp/a%20b/%C3%A9");
        assert_eq!(file_uri(Path::new("C:\\x y")), "file:///C:/x%20y");
    }

    #[test]
    fn only_verbatim_drive_paths_lose_their_prefix() {
        assert_eq!(without_verbatim_prefix(r"\\?\C:\Users\me"), Some(r"C:\Users\me"));
        for other in [r"\\?\UNC\host\share", r"\\?\Volume{1}\x", r"\\?\C:", r"C:\Users\me", "/tmp/x"] {
            assert_eq!(without_verbatim_prefix(other), None, "{other}");
        }
    }

    #[test]
    fn odd_id_details_truncate_long_strings() {
        let detail = describe_odd_id(&Id::Str("x".repeat(1000)));
        assert_eq!(detail, format!("\"{}…\" (1000 characters)", "x".repeat(20)));
    }

    #[test]
    fn odd_id_details_escape_control_characters() {
        let detail = describe_odd_id(&Id::Str(format!("\n\u{1b}\"\\é{}", "x".repeat(40))));
        assert_eq!(detail, r#""\n\u{1b}\"\\éxxxxxxxxxxxxxxx…" (45 characters)"#);
        assert_eq!(describe_odd_id(&Id::Str("\n\u{1b}\"\\é".into())), r#""\n\u{1b}\"\\é""#);
    }

    fn observed_run(name: &'static str, leftovers: Vec<ProcInfo>, scan_error: Option<&str>) -> ScenarioRun {
        ScenarioRun {
            name,
            results: Vec::new(),
            startup_error: None,
            observed: Some(Observations {
                problems: Vec::new(),
                cut_short: None,
                content_types: Vec::new(),
                non_ascii: None,
                miscounted: Vec::new(),
                unchecked: 0,
                killed: false,
                leftovers,
                unconfirmed: None,
                coverage: Coverage::GroupAndEscaped,
                scan_error: scan_error.map(str::to_string),
                not_stopped: Vec::new(),
                limit: None,
                undecoded: None,
                messages: Vec::new(),
                initialized_at: None,
                j3_incomplete: None,
                abandoned_at: None,
                j3_exercise: None,
                l2_encoding: None,
                l2_unseen: None,
                unmatched: Vec::new(),
                answered: Vec::new(),
                answered_methods: HashMap::new(),
                sent: Vec::new(),
                server_requests: Vec::new(),
            }),
            transcript: None,
            mutation: None,
        }
    }

    fn server_request(at: u64, id: &str, began: Option<u64>) -> ServerRequest {
        ServerRequest {
            at: Duration::from_millis(at),
            id: Id::Str(id.into()),
            method: "window/workDoneProgress/create".into(),
            answer_began: began.map(Duration::from_millis),
            answered_at: began.map(|b| Duration::from_millis(b + 1)),
        }
    }

    /// A run in which the server sent `requests`, and lspcheck sent request
    /// "a" at 50 ms, answered when `answered`.
    fn j7_run(requests: Vec<ServerRequest>, answered: bool) -> [ScenarioRun; 1] {
        let mut run = observed_run("lifecycle", vec![], None);
        let o = run.observed.as_mut().unwrap();
        o.server_requests = requests;
        o.sent = vec![(Duration::from_millis(50), Id::Str("a".into()))];
        if answered {
            o.answered = vec![(Duration::from_millis(60), Id::Str("a".into()))];
        }
        [run]
    }

    #[test]
    fn j7_fails_on_reuse_before_an_answer_begins_or_after_an_incomplete_answer() {
        // Read before the first answer began: the server couldn't have had it.
        let r = judge_j7(&j7_run(vec![server_request(10, "1", Some(20)), server_request(15, "1", Some(25))], true));
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        // Never answered: still outstanding.
        let r = judge_j7(&j7_run(vec![server_request(10, "1", None), server_request(30, "1", None)], true));
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        assert!(r.detail.contains("never answered"), "{}", r.detail);
        let mut incomplete = server_request(10, "1", Some(20));
        incomplete.answered_at = None;
        let r = judge_j7(&j7_run(vec![incomplete, server_request(30, "1", Some(35))], true));
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        assert!(r.detail.contains("never answered in full"), "{}", r.detail);
        // Read after the answer began: the server may have read it first.
        let r = judge_j7(&j7_run(vec![server_request(10, "1", Some(20)), server_request(20, "1", Some(25))], true));
        assert_eq!(r.verdict, Verdict::Pass, "{}", r.detail);
        // Different ids at the same time are fine.
        let r = judge_j7(&j7_run(vec![server_request(10, "1", Some(20)), server_request(10, "2", Some(25))], true));
        assert_eq!(r.verdict, Verdict::Pass, "{}", r.detail);
    }

    #[test]
    fn j7_reuse_matches_exact_id_values_in_read_order() {
        let mut requests = vec![
            server_request(10, "1", Some(20)),
            server_request(30, "1", Some(40)),
            server_request(35, "2", None),
            server_request(36, "1", Some(50)),
            server_request(37, "2", None),
        ];
        let (earlier, later) = reused_server_id(&requests).unwrap();
        assert!(std::ptr::eq(earlier, &requests[1]));
        assert!(std::ptr::eq(later, &requests[3]));

        requests[0].id = Id::int(1);
        requests[1].id = Id::Str("1".into());
        assert!(reused_server_id(&requests[..2]).is_none());
        requests[0].answered_at = None;
        requests[1].id = Id::from_value(&serde_json::from_str::<Value>("1.0").unwrap());
        let (earlier, later) = reused_server_id(&requests[..2]).unwrap();
        assert!(std::ptr::eq(earlier, &requests[0]));
        assert!(std::ptr::eq(later, &requests[1]));
    }

    #[test]
    fn j7_handles_a_large_burst_of_distinct_request_ids() {
        let mut requests: Vec<_> = (0..100_000).map(|i| server_request(i, &i.to_string(), None)).collect();
        assert!(reused_server_id(&requests).is_none());
        requests.push(server_request(100_000, "99999", None));
        let (earlier, later) = reused_server_id(&requests).unwrap();
        assert!(std::ptr::eq(earlier, &requests[99_999]));
        assert!(std::ptr::eq(later, &requests[100_000]));
    }

    #[test]
    fn j7_passes_only_on_service_seen_after_an_answer() {
        assert_eq!(judge_j7(&j7_run(vec![], true)).verdict, Verdict::NotExercised);
        // Answered after lspcheck's request was sent: nothing seen since.
        let r = judge_j7(&j7_run(vec![server_request(55, "1", Some(56))], true));
        assert_eq!(r.verdict, Verdict::NotExercised, "{}", r.detail);
        // lspcheck's later request went unanswered: that may not be the answer's doing.
        let r = judge_j7(&j7_run(vec![server_request(10, "1", Some(20))], false));
        assert_eq!(r.verdict, Verdict::Error, "{}", r.detail);
        // Missed output may have held a reused id.
        let mut runs = j7_run(vec![server_request(10, "1", Some(20))], true);
        runs[0].observed.as_mut().unwrap().limit = Some((Duration::from_millis(5), "skipped a frame".into()));
        assert_eq!(judge_j7(&runs).verdict, Verdict::Error);
    }

    #[test]
    fn an_unreadable_frame_makes_j1_j2_j5_and_j7_errors_not_unexercised() {
        // With no readable message, response or server request, each check
        // would otherwise say it wasn't exercised. A frame lspcheck couldn't
        // read might have held what it judges, so each is an error instead.
        for cut_short in [false, true] {
            let run = || {
                let mut run = observed_run("lifecycle", vec![], None);
                let o = run.observed.as_mut().unwrap();
                let at = Duration::from_millis(5);
                if cut_short {
                    o.cut_short = Some((at, "the stream ended inside a frame".into()));
                } else {
                    o.problems.push((at, Problem::NotJson { body: b"?".to_vec(), error: "expected value".into() }));
                }
                [run]
            };
            for r in [judge_j1(&run()), judge_j2(&run()), judge_j5(&run()), judge_j7(&run())] {
                assert_eq!(r.verdict, Verdict::Error, "{}: {}", r.id, r.detail);
                assert!(r.detail.contains("a frame couldn't be read"), "{}: {}", r.id, r.detail);
            }
        }
    }

    #[test]
    fn a_documents_failure_before_its_evidence_errors_every_check() {
        for detail in [
            "initialize didn't succeed: the server closed its stdout without replying to initialize",
            "lspcheck couldn't send didOpen: the server's stdin is closed",
        ] {
            let results = documents_unjudged(detail);
            let ids: Vec<&str> = results.iter().map(|r| r.id).collect();
            let scenario = SCENARIOS.iter().find(|s| s.name == "documents").expect("the documents scenario");
            assert_eq!(ids, scenario.checks);
            assert_eq!(ids, ["D1", "D2", "D3", "D4", "D5", "D6"]);
            assert!(results.iter().all(|r| r.verdict == Verdict::Error && r.detail == detail));
        }
    }

    #[test]
    fn a_leak_stands_when_another_scenarios_search_failed() {
        let leak = ProcInfo { pid: 42, ppid: 1, pgid: 42, name: "helper".into() };
        let runs =
            [observed_run("lifecycle", vec![leak], None), observed_run("pre-initialize", vec![], Some("no /proc"))];
        let r = judge_l9(&runs, &[]);
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        assert!(r.detail.contains("helper"), "{}", r.detail);
        // Without the leak, the failed search makes the result unknown.
        let runs = [observed_run("lifecycle", vec![], None), observed_run("pre-initialize", vec![], Some("no /proc"))];
        assert_eq!(judge_l9(&runs, &[]).verdict, Verdict::Error);
    }

    #[test]
    fn allowed_names_ignore_case_only_on_windows() {
        let helper = ProcInfo { pid: 42, ppid: 0, pgid: 0, name: "Helper.exe".into() };
        let runs = [observed_run("lifecycle", vec![helper], None)];
        let judge = |allowed: &str| judge_l9(&runs, &[allowed.into()]).verdict;
        assert_eq!(judge("Helper.exe"), Verdict::Pass);
        assert_eq!(judge("helper.EXE"), if cfg!(windows) { Verdict::Pass } else { Verdict::Fail });
        // The extension is part of the name.
        assert_eq!(judge("Helper"), Verdict::Fail);
    }

    #[test]
    fn a_server_still_running_after_a_quiet_timeout_fails_only_if_it_had_all_it_needed() {
        let ms = Duration::from_millis;
        // exit was written at 1 s, with a 100 ms timeout. The server asked
        // just after it, lspcheck answered in full by 1009 ms and went quiet
        // at 1010 ms, and saw the server running a whole timeout later.
        let quiet = Quiet {
            sent: ms(1000),
            due: ms(1100),
            since: ms(1010),
            after: Some("lspcheck answered its window/workDoneProgress/create request \"ask\"".into()),
            seen: ms(1111),
        };
        let early = server_request(10, "early", Some(20));
        let ask = server_request(1005, "ask", Some(1008));
        let log = (ms(500), Message::classify(json!({"jsonrpc": "2.0", "method": "window/logMessage"})));
        let judge = |quiet: &Quiet, read: u64, requests: &[ServerRequest], messages: &[_], missed: Option<&str>| {
            unquiet(quiet, Some(ms(read)), requests, messages, missed.map(str::to_string))
        };
        let breach = |why: Option<String>, says: &str| {
            let why = why.unwrap_or_else(|| panic!("no breach where one says {says:?}"));
            assert!(why.contains(says), "{why}");
        };
        let (requests, messages) = ([early.clone(), ask.clone()], [log.clone()]);
        assert_eq!(judge(&quiet, 1005, &requests, &messages, None), None);
        // A request read after Q, still queued when lspcheck looked.
        let late = server_request(1050, "late", None);
        breach(judge(&quiet, 1050, &[early.clone(), ask.clone(), late], &messages, None), "stdout 0.050 s after exit");
        // One read before Q but answered after it, and one never answered.
        let mut slow = ask.clone();
        slow.answered_at = Some(ms(1050));
        let says = "finished answering its window/workDoneProgress/create request \"ask\" only 0.050 s after exit";
        breach(judge(&quiet, 1005, &[early.clone(), slow], &messages, None), says);
        let unanswered = server_request(1005, "ask", None);
        breach(judge(&quiet, 1005, &[early, unanswered], &messages, None), "never finished answering");
        // A stdout byte read after lspcheck began stopping the server.
        breach(judge(&quiet, 1200, &requests, &messages, None), "read more of its stdout 0.200 s after exit");
        // A lost span, which (like stopped inspection) comes as `missed`.
        breach(judge(&quiet, 1005, &requests, &messages, Some("a frame was skipped")), "a frame was skipped");
        // A message that isn't JSON-RPC, which lspcheck doesn't answer.
        let invalid = (ms(500), Message::classify(json!({"id": 1, "method": "x"})));
        breach(judge(&quiet, 1005, &requests, &[log, invalid], None), "isn't JSON-RPC");
        // Q after the deadline, or a look less than a whole timeout after Q.
        let busy = Quiet { since: ms(1101), seen: ms(1202), ..quiet.clone() };
        breach(judge(&busy, 1005, &requests, &messages, None), "output 0.101 s after exit, past the 0.1 s deadline");
        let hasty = Quiet { seen: ms(1105), ..quiet };
        breach(judge(&hasty, 1005, &requests, &messages, None), "running only 0.105 s after exit");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_request_read_only_after_the_exit_deadline_keeps_a_running_server_from_failing() {
        // On exit, the server asks a request, creates the marker, and exits
        // once it reads an answer.
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("asked");
        let script = r#"import json, os, sys
def read():
    header = sys.stdin.buffer.readline()
    if not header:
        return None
    length = int(header.split(b':')[1])
    sys.stdin.buffer.readline()
    return json.loads(sys.stdin.buffer.read(length))
while (message := read()) is not None:
    if message.get('method') == 'exit':
        body = json.dumps({'jsonrpc': '2.0', 'id': 'asked', 'method': 'window/workDoneProgress/create',
                           'params': {'token': 't'}}).encode()
        os.write(1, b'Content-Length: %d\r\n\r\n' % len(body) + body)
        open(sys.argv[1], 'w').close()
        if read() is not None:
            sys.exit(1)
"#;
        let mut cfg = mutation_test_config("exit 0");
        cfg.exit_timeout = Duration::ZERO;
        cfg.server = ServerCommand::new(&[
            "python3".into(),
            "-I".into(),
            "-c".into(),
            script.into(),
            marker.to_str().unwrap().into(),
        ]);
        let mut ctx = mutation_test_ctx(&cfg, 1024 * 1024).await;
        ctx.s.notify("exit", None).await.unwrap();
        // Block without awaiting, as lspcheck does while it decodes a large
        // frame: the request is in the pipe, and can be read only once the
        // wait has begun, which with no timeout is past its deadline.
        let limit = std::time::Instant::now() + Duration::from_secs(30);
        while !marker.exists() {
            assert!(std::time::Instant::now() < limit, "the script didn't ask");
            std::thread::sleep(Duration::from_millis(5));
        }
        judge_exit(&mut ctx, "L7", 1).await;
        let Ctx { s, mut results, .. } = ctx;
        let finish = s.finish(Duration::from_millis(200)).await;
        for r in &mut results {
            r.settle(&finish);
        }
        let r = &results[0];
        assert_eq!(r.verdict, Verdict::Error, "{}", r.detail);
        assert!(r.detail.contains("waiting on lspcheck"), "{}", r.detail);
    }

    #[test]
    fn a_process_found_through_an_unconfirmed_link_fails_nothing() {
        // The group member 42 is the server's; 43 is listed as its child in
        // another session, a link lspcheck couldn't confirm.
        let member = ProcInfo { pid: 42, ppid: 1, pgid: 41, name: "worker".into() };
        let linked = ProcInfo { pid: 43, ppid: 42, pgid: 43, name: "helper".into() };
        let run = |leftovers: Vec<ProcInfo>| {
            let mut run = observed_run("lifecycle", leftovers, None);
            run.observed.as_mut().unwrap().unconfirmed =
                Some(Unconfirmed { processes: vec![linked.clone()], why: "no confirming listing".into() });
            [run]
        };
        let r = judge_l9(&run(vec![]), &[]);
        assert_eq!(r.verdict, Verdict::Error, "{}", r.detail);
        assert!(r.detail.contains("couldn't confirm (no confirming listing): pid 43 (helper)"), "{}", r.detail);
        // A confirmed leftover still fails, and an allowed name is allowed
        // whether or not the link holds.
        let r = judge_l9(&run(vec![member.clone()]), &[]);
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        assert!(r.detail.contains("pid 42 (worker)") && !r.detail.contains("helper"), "{}", r.detail);
        assert_eq!(judge_l9(&run(vec![member]), &["worker".into(), "helper".into()]).verdict, Verdict::Pass);
    }

    #[test]
    fn j3_judges_robustness_scenarios() {
        for name in ["odd-ids", "wrong-params"] {
            let mut run = observed_run(name, vec![], None);
            let o = run.observed.as_mut().unwrap();
            o.initialized_at = Some(Duration::from_millis(10));
            let mut exercise = observed_run("json-rpc", vec![], None);
            exercise.observed.as_mut().unwrap().j3_exercise = Some((Verdict::Pass, String::new()));
            let mut runs = [run, exercise];
            assert_eq!(judge_j3(&runs).verdict, Verdict::Pass, "{name}");
            runs[0].observed.as_mut().unwrap().j3_incomplete = Some("an unreadable frame".into());
            assert_eq!(judge_j3(&runs).verdict, Verdict::Error, "{name}");
            for response in [
                br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}"#.as_slice(),
                br#"{"jsonrpc":"2.0","result":null}"#.as_slice(),
            ] {
                runs[0].observed.as_mut().unwrap().messages =
                    vec![(Duration::from_millis(20), Message::parse(response).unwrap())];
                assert_eq!(judge_j3(&runs).verdict, Verdict::Fail, "{name}");
            }
        }
    }

    #[test]
    fn j3_doesnt_blame_a_parse_error_for_lspchecks_own_truncated_output() {
        // After a write of lspcheck's stopped partway through a frame, a
        // null-id ParseError lawfully answers that malformed input.
        let parse_error =
            Message::parse(br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#).unwrap();
        let run = |abandoned_at: Option<Duration>| {
            let mut r = observed_run("lifecycle", vec![], None);
            let o = r.observed.as_mut().unwrap();
            o.initialized_at = Some(Duration::from_millis(10));
            o.abandoned_at = abandoned_at;
            o.messages = vec![(Duration::from_millis(500), parse_error.clone())];
            let mut exercise = observed_run("json-rpc", vec![], None);
            exercise.observed.as_mut().unwrap().j3_exercise = Some((Verdict::Pass, String::new()));
            [r, exercise]
        };
        assert_eq!(judge_j3(&run(None)).verdict, Verdict::Fail);
        assert_ne!(judge_j3(&run(Some(Duration::from_millis(100)))).verdict, Verdict::Fail);
        // A reply read before the truncated write began still counts.
        assert_eq!(judge_j3(&run(Some(Duration::from_millis(600)))).verdict, Verdict::Fail);
    }

    fn idless_error(code: i64, text: &str) -> Message {
        Message::classify(json!({"jsonrpc": "2.0", "id": null, "error": {"code": code, "message": text}}))
    }

    #[test]
    fn c3_counts_only_the_cancel_method_named_as_a_whole() {
        let names = |text: &str| cancel_not_found(&idless_error(-32601, text));
        assert!(names("Unhandled method $/cancelRequest"));
        assert!(names("method '$/cancelRequest' not found."));
        assert!(names("$/cancelRequestMetrics, then $/cancelRequest"));
        assert!(!names("initialized failed to register $/cancelRequestMetrics"));
        assert!(!names("unknown method $/cancelRequest_v2 or $/cancelRequest/x"));
        assert!(!names("lsp$/cancelRequest"));
        assert!(!names("Unhandled method cancelRequest"));
        // Only a MethodNotFound: another error naming it may answer `initialized`.
        assert!(!cancel_not_found(&idless_error(-32603, "initialized failed: could not register $/cancelRequest")));
        let no_id = json!({"jsonrpc": "2.0", "error": {"code": -32601, "message": "Unhandled method $/cancelRequest"}});
        assert!(cancel_not_found(&Message::classify(no_id)));
    }

    #[test]
    fn c3_counts_only_replies_read_once_the_first_cancel_began() {
        // The first cancel's write began at 100 ms; `exit` was sent at 200 ms.
        let ms = Duration::from_millis;
        let named = || idless_error(-32601, "Unhandled method $/cancelRequest");
        let messages = vec![
            (ms(99), named()),
            (ms(100), named()),
            (ms(101), named()),
            (ms(150), idless_error(-32603, "internal error")),
            (ms(200), named()),
        ];
        let replies = c3_replies(&messages, 0, ms(100), ms(200));
        let seen: Vec<(&str, bool)> = replies.iter().map(|(what, named)| (&what[..9], *named)).collect();
        assert_eq!(seen, [("at 100 ms", true), ("at 101 ms", true), ("at 150 ms", false)]);
        // Only messages from `from` on are looked at.
        assert_eq!(c3_replies(&messages, 3, ms(0), ms(200)).len(), 1);
    }

    #[test]
    fn an_answer_has_one_outcome_that_j5_accepts() {
        let message = |s: &str| Message::parse(s.as_bytes()).unwrap();
        let answers = [
            r#"{"jsonrpc":"2.0","id":1,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"x"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"x","data":null}}"#,
        ];
        for s in answers {
            assert!(is_answer(&message(s)), "{s}");
            assert_eq!(envelope_problem(&message(s)), None, "{s}");
        }
        let not_answers = [
            r#"{"jsonrpc":"2.0","id":1}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":-32601,"message":"x"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":"-32601","message":"x"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":2147483648,"message":"x"}}"#,
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":7}}"#,
        ];
        for s in not_answers {
            assert!(!is_answer(&message(s)), "{s}");
            // J5 fails each one, for the same reason.
            assert_eq!(envelope_problem(&message(s)), answer_problem(&message(s)), "{s}");
            assert!(answer_problem(&message(s)).is_some(), "{s}");
        }
        assert!(!is_answer(&message(r#"{"jsonrpc":"2.0","method":"m"}"#)));
    }

    fn j5_causes(value: Value) -> Vec<String> {
        let mut run = observed_run("lifecycle", vec![], None);
        run.observed.as_mut().unwrap().messages.push((Duration::ZERO, Message::classify(value)));
        let result = judge_j5(&[run]);
        assert_eq!(result.verdict, Verdict::Fail);
        result.causes.into_iter().collect()
    }

    #[test]
    fn j5_records_independent_violations_in_the_same_message() {
        assert_eq!(
            j5_causes(json!({"jsonrpc":"2.0","id":1,"error":{"code":"bad","message":7}})),
            ["error-code", "error-message"]
        );
        assert_eq!(
            j5_causes(json!({"jsonrpc":"2.0","id":false,"result":0,"error":{}})),
            ["error-code", "error-message", "response-id-type", "result-and-error"]
        );
        assert_eq!(j5_causes(json!({"method":"m","id":null,"params":false})), ["jsonrpc", "params", "request-id-null"]);
    }

    #[test]
    fn j5_error_code_cause_uses_the_lsp_range_on_both_sides_of_i64_max() {
        for code in [i64::MAX as u64, i64::MAX as u64 + 1] {
            assert_eq!(j5_causes(json!({"jsonrpc":"2.0","id":1,"error":{"code":code,"message":"x"}})), ["error-code"]);
        }
    }

    #[test]
    fn k2_causes_include_methods_beyond_the_detail_limit() {
        let mut run = observed_run("lifecycle", vec![], None);
        let o = run.observed.as_mut().unwrap();
        for i in 0..K2_NAMED {
            o.messages.push((
                Duration::ZERO,
                Message::classify(json!({
                    "jsonrpc":"2.0", "method":"window/logMessage", "params":{"type": 90 + i, "message":"x"}
                })),
            ));
        }
        o.messages.push((
            Duration::ZERO,
            Message::classify(json!({
                "jsonrpc":"2.0", "method":"workspace/configuration", "id":1, "params":{}
            })),
        ));
        let result = judge_k2(&[run]);
        assert_eq!(result.verdict, Verdict::Fail);
        assert!(!result.detail.contains("workspace/configuration"));
        assert_eq!(
            result.causes.into_iter().collect::<Vec<_>>(),
            ["notification:window/logMessage", "request:workspace/configuration"]
        );
    }

    #[test]
    fn j5_recognises_bad_envelopes() {
        let bad = |s: &str| {
            let m = Message::parse(s.as_bytes()).unwrap();
            let mut causes = BTreeSet::new();
            envelope_causes(&m.value, &mut causes);
            let problem = envelope_problem(&m);
            assert_eq!(problem.is_some(), !causes.is_empty(), "{s}");
            problem
        };
        // Both or neither of result and error.
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{}}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1}"#).is_some());
        // A missing or wrong jsonrpc field.
        assert!(bad(r#"{"id":1,"result":null}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"1.0","id":1,"result":null}"#).is_some());
        // An error code that isn't an integer, or a message that isn't a string.
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"error":{"code":"-32601","message":"x"}}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":7}}"#).is_some());
        // Request ids that JSON-RPC doesn't allow.
        assert!(bad(r#"{"jsonrpc":"2.0","id":null,"method":"m"}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1.5,"method":"m"}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":true,"method":"m"}"#).is_some());
        // Response ids: a string, a whole number or null. `2.0` is a whole
        // number spelled with a fraction, so it stays lawful.
        assert!(bad(r#"{"jsonrpc":"2.0","id":true,"result":null}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":[1],"result":null}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":2.5,"result":null}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","id":2.0,"result":null}"#).is_none());
        // params, when present, is an object or an array.
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"method":"m","params":3}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","method":"m","params":"x"}"#).is_some());
        assert!(bad(r#"{"jsonrpc":"2.0","method":"m","params":null}"#).is_some());
        // Well-formed envelopes.
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"method":"m"}"#).is_none());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"method":"m","params":{}}"#).is_none());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"method":"m","params":[]}"#).is_none());
        assert!(bad(r#"{"jsonrpc":"2.0","method":"m"}"#).is_none());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).is_none());
        assert!(bad(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"x"}}"#).is_none());
    }

    #[test]
    fn j2_blames_only_unexplained_unmatched_responses() {
        let u = |id: Id| Unmatched {
            at: Duration::ZERO,
            id,
            duplicate: false,
            unsent: false,
            early: false,
            aborted: false,
            loose: None,
        };
        let mut unsent = u(Id::int(1));
        unsent.unsent = true;
        assert!(j2_blames(&unsent));
        let mut duplicate = u(Id::int(1));
        duplicate.duplicate = true;
        assert!(j2_blames(&duplicate));
        let mut early = u(Id::int(1));
        early.early = true;
        assert!(j2_blames(&early));
        // A response to a write that failed, a null id, and J1's loose ids are
        // lawful as far as J2 is concerned.
        let mut aborted = u(Id::int(1));
        aborted.aborted = true;
        assert!(!j2_blames(&aborted));
        let mut null = u(Id::Null);
        null.unsent = true;
        assert!(!j2_blames(&null));
        let mut loose = u(Id::int(1));
        loose.unsent = true;
        loose.loose = Some(Id::Str("1".into()));
        assert!(!j2_blames(&loose));
    }

    /// A run in which the server sent `messages`, the responses among them
    /// answering requests for the methods given by their index.
    fn k2_run(messages: Vec<Value>, methods: &[(usize, &str)]) -> [ScenarioRun; 1] {
        let mut run = observed_run("documents", vec![], None);
        let o = run.observed.as_mut().unwrap();
        o.messages = messages
            .into_iter()
            .enumerate()
            .map(|(i, v)| (Duration::from_millis(i as u64), Message::classify(v)))
            .collect();
        o.answered_methods = methods.iter().map(|(i, m)| (*i, m.to_string())).collect();
        [run]
    }

    #[test]
    fn k2_judges_results_and_the_servers_params() {
        let response = |result: Value| json!({"jsonrpc": "2.0", "id": 1, "result": result});
        let log = |params: Value| json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": params});
        let good = k2_run(
            vec![
                response(json!({"contents": "x"})),
                log(json!({"type": 3, "message": "x"})),
                json!({"jsonrpc": "2.0", "id": 7, "method": "window/workDoneProgress/create", "params": {"token": 1}}),
            ],
            &[(0, "textDocument/hover")],
        );
        let r = judge_k2(&good);
        assert_eq!(r.verdict, Verdict::Pass, "{}", r.detail);
        assert_eq!(r.detail, "1 result(s), 1 server request(s) and 1 notification(s) were of their types");
        // Not judged: shutdown's result (L4's), errors (J5's), a response to
        // a request whose method lspcheck doesn't know, methods the
        // meta-model lacks, notifications only a client sends, and requests
        // without a params type.
        let unjudged = k2_run(
            vec![
                response(json!({})),
                json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32601, "message": "x"}}),
                response(json!(3)),
                response(json!(3)),
                json!({"jsonrpc": "2.0", "method": "lspcheck/custom", "params": 3}),
                json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": 3}),
                json!({"jsonrpc": "2.0", "id": 8, "method": "workspace/codeLens/refresh"}),
            ],
            &[(0, "shutdown"), (1, "textDocument/hover"), (3, "lspcheck/probe")],
        );
        let r = judge_k2(&unjudged);
        assert_eq!(r.verdict, Verdict::NotExercised, "{}", r.detail);
        // Absent params where the meta-model gives a type are a violation.
        let r = judge_k2(&k2_run(vec![json!({"jsonrpc": "2.0", "method": "window/showMessage"})], &[]));
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        assert_eq!(
            r.detail,
            "1 violation(s): in documents at 0 ms, a window/showMessage notification: params is missing; required: \
             ShowMessageParams"
        );
    }

    #[test]
    fn k2_unreadable_frames_are_inconclusive_even_without_subjects() {
        let log =
            |kind| json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"type": kind, "message": "x"}});
        for (messages, expected) in
            [(vec![], Verdict::Error), (vec![log(3)], Verdict::Error), (vec![log(9)], Verdict::Fail)]
        {
            let mut runs = k2_run(messages, &[]);
            runs[0]
                .observed
                .as_mut()
                .unwrap()
                .problems
                .push((Duration::ZERO, Problem::NotJson { body: b"?".to_vec(), error: "expected value".into() }));
            let r = judge_k2(&runs);
            assert_eq!(r.verdict, expected, "{}", r.detail);
            assert_eq!(judge_k2_within(&runs, 0).verdict, Verdict::Error);
        }
        assert_eq!(judge_k2(&k2_run(vec![], &[])).verdict, Verdict::NotExercised);
    }

    #[test]
    fn k2_stops_validating_when_the_runs_budget_is_spent() {
        let log = |kind: Value| json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"type": kind, "message": "x"}});
        // The first message takes the whole budget; the bad second one isn't
        // judged, which is lspcheck's limit and not a failure.
        let runs = k2_run(vec![log(json!(3)), log(json!(9))], &[]);
        assert_eq!(judge_k2(&runs).verdict, Verdict::Fail);
        let spent = metamodel::validate_spending(
            metamodel::model().server_params("window/logMessage", false).unwrap(),
            &json!({"type": 3, "message": "x"}),
            "params",
            metamodel::NODE_BUDGET,
        )
        .1;
        let r = judge_k2_within(&runs, spent);
        assert_eq!(r.verdict, Verdict::Pass, "{}", r.detail);
        assert!(
            r.detail.ends_with(&format!("; 1 message(s) not judged, after validating took the run's {spent} steps")),
            "{}",
            r.detail
        );
    }

    #[test]
    fn k2_names_a_few_distinct_violations_and_counts_them_all() {
        let symbols = json!([{"kind": 13}, {"name": 1, "kind": 13}]);
        let messages = (0..7)
            .map(|i| match i {
                0..3 => json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"type": 9, "message": "x"}}),
                _ => json!({"jsonrpc": "2.0", "id": i, "result": symbols}),
            })
            .collect();
        let r = judge_k2(&k2_run(messages, &[(3, "workspace/symbol"), (4, "textDocument/documentSymbol")]));
        assert_eq!(r.verdict, Verdict::Fail, "{}", r.detail);
        // Three log messages, one workspace/symbol result and one
        // documentSymbol result; each log message is named once.
        assert!(
            r.detail.starts_with("5 violation(s): in documents at 0 ms, a window/logMessage notification:"),
            "{}",
            r.detail
        );
        assert_eq!(r.detail.matches("window/logMessage").count(), 1, "{}", r.detail);
        assert!(r.detail.contains("in documents at 3 ms, the result of workspace/symbol"), "{}", r.detail);
        assert!(r.detail.contains("in documents at 4 ms, the result of textDocument/documentSymbol"), "{}", r.detail);
        assert!(r.detail.ends_with("; 2 more, repeating these or not named"), "{}", r.detail);
    }

    #[test]
    fn l2_fails_on_another_scenarios_unoffered_encoding() {
        let with_encoding = |name: &'static str, l2: Option<(Verdict, &str)>| {
            let mut run = observed_run(name, Vec::new(), None);
            run.observed.as_mut().unwrap().l2_encoding = l2.map(|(v, d)| (v, d.to_string()));
            run
        };
        let mut lifecycle = with_encoding("lifecycle", Some((Verdict::Pass, "")));
        lifecycle.results.push(result("lifecycle", "L2", Verdict::Pass, "the profile offered [\"utf-16\"]"));
        let mut runs = vec![
            lifecycle,
            with_encoding(
                "documents",
                Some((Verdict::Fail, "positionEncoding \"utf-8\" is not one of the offered []")),
            ),
            with_encoding("framing", None),
            with_encoding("capabilities", Some((Verdict::Pass, "positionEncoding \"utf-16\" wasn't in the offer"))),
        ];
        settle_l2(&mut runs);
        // It comes from the scenario that saw the violation, whose
        // transcript the report links.
        let l2 = &runs[0].results[0];
        assert_eq!(
            (l2.scenario, l2.verdict, l2.detail.as_str()),
            (
                "documents",
                Verdict::Fail,
                "in the documents scenario, positionEncoding \"utf-8\" is not one of the offered []"
            )
        );
        // The lifecycle scenario's own failure comes first.
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Fail, "the result has no capabilities");
        settle_l2(&mut runs);
        assert!(
            runs[0].results[0]
                .detail
                .starts_with("in the lifecycle scenario, the result has no capabilities; in the documents")
        );
        assert_eq!(runs[0].results[0].scenario, "lifecycle");
        // The same failure in the lifecycle scenario is named with the others.
        let utf8 = "positionEncoding \"utf-8\" is not one of the offered []";
        runs[0].observed.as_mut().unwrap().l2_encoding = Some((Verdict::Fail, utf8.into()));
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Fail, utf8);
        settle_l2(&mut runs);
        assert_eq!(runs[0].results[0].detail, format!("in the lifecycle and documents scenarios, {utf8}"));
        assert_eq!(runs[0].results[0].scenario, "lifecycle");
        // Passes elsewhere change nothing.
        runs.remove(1);
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Fail, utf8);
        settle_l2(&mut runs);
        assert_eq!(runs[0].results[0].detail, utf8);
        runs[0].observed.as_mut().unwrap().l2_encoding = Some((Verdict::Pass, String::new()));
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Pass, "");
        settle_l2(&mut runs);
        assert_eq!((runs[0].results[0].verdict, runs[0].results[0].detail.as_str()), (Verdict::Pass, ""));
    }

    #[test]
    fn l2_fails_on_a_seen_unoffered_encoding_even_when_the_lifecycle_scenario_ended_in_error() {
        let utf8 = "positionEncoding \"utf-8\" is not one of the offered [\"utf-16\"]";
        let blocked = "initialized: lspcheck couldn't write to the server's stdin";
        let mut lifecycle = observed_run("lifecycle", Vec::new(), None);
        lifecycle.observed.as_mut().unwrap().l2_encoding = Some((Verdict::Fail, utf8.into()));
        lifecycle.results.push(result("lifecycle", "L2", Verdict::Error, blocked));
        let mut runs = vec![lifecycle];
        settle_l2(&mut runs);
        let l2 = &runs[0].results[0];
        assert_eq!((l2.scenario, l2.verdict, l2.detail.as_str()), ("lifecycle", Verdict::Fail, utf8));
        // Another scenario's failure beats it too.
        let mut documents = observed_run("documents", Vec::new(), None);
        documents.observed.as_mut().unwrap().l2_encoding = Some((Verdict::Fail, utf8.into()));
        runs[0].observed.as_mut().unwrap().l2_encoding = None;
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Error, blocked);
        runs.push(documents);
        settle_l2(&mut runs);
        let l2 = &runs[0].results[0];
        assert_eq!(
            (l2.verdict, l2.detail.as_str()),
            (Verdict::Fail, format!("in the documents scenario, {utf8}").as_str())
        );
    }

    #[test]
    fn terminal_keeps_the_lifecycle_error_when_another_scenarios_failure_replaces_l2() {
        let mut lifecycle = observed_run("lifecycle", Vec::new(), None);
        lifecycle.startup_error = Some(StartupError::Initialize("SDK unavailable".into()));
        lifecycle.results.push(result("lifecycle", "L2", Verdict::Error, "SDK unavailable"));
        lifecycle.results.push(result("lifecycle", "L4", Verdict::Error, "not reached"));
        let mut documents = observed_run("documents", Vec::new(), None);
        documents.observed.as_mut().unwrap().l2_encoding = Some((Verdict::Fail, "unoffered encoding".into()));
        let mut runs = [lifecycle, documents];
        for settled in [false, true] {
            if settled {
                settle_l2(&mut runs);
            }
            let mut out = Vec::new();
            crate::report::print_terminal(&mut out, "server", None, &runs, true).unwrap();
            let text = String::from_utf8(out).unwrap();
            assert_eq!(text.matches("SDK unavailable").count(), 1, "{text}");
            assert_eq!(text.contains("unoffered encoding"), settled, "{text}");
        }
    }

    #[test]
    fn l2_cant_pass_when_a_first_initialize_may_have_been_answered_in_missed_output() {
        let with = |name: &'static str, unseen: Option<&str>| {
            let mut run = observed_run(name, Vec::new(), None);
            run.observed.as_mut().unwrap().l2_unseen = unseen.map(String::from);
            run
        };
        let skipped = "a 1048661-byte frame is over lspcheck's 1048576-byte inspection limit (--max-frame-mib), so it \
                       wasn't checked";
        let mut lifecycle = with("lifecycle", None);
        lifecycle.results.push(result("lifecycle", "L2", Verdict::Pass, "the profile offered [\"utf-16\"]"));
        let mut runs = vec![lifecycle, with("framing", None), with("documents", Some(skipped))];
        settle_l2(&mut runs);
        let l2 = &runs[0].results[0];
        assert_eq!(
            (l2.scenario, l2.verdict, l2.detail.clone()),
            (
                "documents",
                Verdict::Error,
                format!(
                    "inconclusive, because a first initialize got no result lspcheck saw, and it may have been in \
                     output lspcheck didn't see: in the documents scenario, {skipped} (the profile offered \
                     [\"utf-16\"])"
                )
            )
        );
        // A violation seen elsewhere still fails it.
        let utf8 = "positionEncoding \"utf-8\" is not one of the offered [\"utf-16\"]";
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Pass, "");
        runs[1].observed.as_mut().unwrap().l2_encoding = Some((Verdict::Fail, utf8.into()));
        settle_l2(&mut runs);
        let l2 = &runs[0].results[0];
        assert_eq!((l2.scenario, l2.verdict), ("framing", Verdict::Fail));
        // So does the lifecycle scenario's own failure.
        runs[1].observed.as_mut().unwrap().l2_encoding = None;
        runs[0].results[0] = result("lifecycle", "L2", Verdict::Fail, "the result has no capabilities");
        settle_l2(&mut runs);
        assert_eq!(runs[0].results[0].verdict, Verdict::Fail);
    }

    #[test]
    fn every_check_is_reported_exactly_once() {
        let mut seen: Vec<&str> = CROSS_CUTTING.to_vec();
        for s in SCENARIOS {
            for id in s.checks {
                assert!(!seen.contains(id), "{id} is reported twice");
                seen.push(id);
            }
        }
        for id in &seen {
            info(id);
        }
        assert_eq!(seen.len(), CATALOGUE.len(), "every catalogued check is reported");
    }

    fn scenario_run(name: &'static str, results: Vec<CheckResult>) -> ScenarioRun {
        ScenarioRun { name, results, observed: None, startup_error: None, transcript: None, mutation: None }
    }

    #[test]
    fn d1_combines_the_methods_only_failing_scenarios_recorded() {
        let (symbols, publish) = ("textDocument/documentSymbol", PUBLISH_DIAGNOSTICS);
        let d1 = |scenario, methods: &[&str]| {
            let verdict = if methods.is_empty() { Verdict::Pass } else { Verdict::Fail };
            let mut r = result(scenario, "D1", verdict, "");
            r.causes = methods.iter().map(|m| m.to_string()).collect();
            scenario_run(scenario, vec![r])
        };
        for (own, theirs, combined) in [
            (&[publish][..], &[symbols][..], &[symbols, publish][..]),
            (&[], &[symbols], &[symbols]),
            (&[publish], &[], &[publish]),
            (&[], &[], &[]),
        ] {
            let mut runs = vec![d1("documents", own), d1(MUTATION, theirs)];
            combine_extended(&mut runs);
            assert_eq!(Vec::from_iter(&runs[0].results[0].causes), combined);
        }
    }

    #[test]
    fn position_causes_are_the_methods_whose_positions_are_judged() {
        // Every shape `text::positions` reads, whatever the method.
        let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}});
        let params =
            json!({"textDocument": {"uri": "file:///a"}, "uri": "file:///a", "diagnostics": [{"range": range}]});
        let one = json!({
            "uri": "file:///a", "range": range, "selectionRange": range, "position": range["start"],
            "startLine": 0, "startCharacter": 0, "ranges": [range],
        });
        let shapes = [one.clone(), json!([one]), json!({"items": [one]})];
        let judged = |method: &str| {
            let found = shapes.iter().flat_map(|r| text::positions(method, &params, Some(r)));
            found.into_iter().any(|f| !f.at.is_empty())
        };
        let caps: serde_json::Map<String, Value> = [
            "documentSymbol",
            "foldingRange",
            "documentLink",
            "codeLens",
            "inlayHint",
            "documentFormatting",
            "diagnostic",
            "hover",
            "documentHighlight",
            "selectionRange",
        ]
        .iter()
        .map(|c| (format!("{c}Provider"), json!(true)))
        .collect();
        let asked = document_requests(&json!(caps), "file:///a", &documents::doc_a(), Encoding::Utf16);
        let asked: Vec<&str> = asked.iter().map(|(method, _)| *method).collect();
        assert_eq!(asked.len(), caps.len());
        let model = metamodel::model();
        let methods = model.requests.keys().chain(model.notifications.keys()).map(String::as_str);
        for method in methods.chain(["PRIVATE"]) {
            let read = judged(method);
            let documents = read && (method == PUBLISH_DIAGNOSTICS || asked.contains(&method));
            let mutation = read && (method == PUBLISH_DIAGNOSTICS || capabilities::methods().contains(&method));
            assert_eq!(documents::is_position_method(method, true), documents || mutation, "{method}");
            assert_eq!(documents::is_position_method(method, false), documents, "{method}");
        }
    }

    #[test]
    fn the_mutation_scenarios_verdicts_combine_with_their_own_scenarios() {
        let mut runs = vec![
            scenario_run(
                "documents",
                vec![
                    result("documents", "D1", Verdict::Pass, "fine"),
                    result("documents", "D2", Verdict::Fail, "own counter"),
                    result("documents", "D6", Verdict::Skip, "no selectionRangeProvider"),
                ],
            ),
            scenario_run("capabilities", vec![result("capabilities", "K1", Verdict::NotExercised, "none")]),
            scenario_run(
                MUTATION,
                vec![
                    result(MUTATION, "M1", Verdict::Pass, ""),
                    result(MUTATION, "D1", Verdict::Fail, "inside a character"),
                    result(MUTATION, "D2", Verdict::Fail, "runs ahead"),
                    result(MUTATION, "K1", Verdict::Fail, "MethodNotFound"),
                ],
            ),
        ];
        combine_extended(&mut runs);
        let got = |id: &str| runs.iter().flat_map(|r| &r.results).filter(|r| r.id == id).collect::<Vec<_>>();
        // One result per check, from the scenario whose verdict wins.
        let d1 = got("D1");
        assert_eq!((d1.len(), d1[0].verdict, d1[0].scenario), (1, Verdict::Fail, MUTATION));
        assert_eq!(
            d1[0].detail,
            "FAIL in the mutation scenario: inside a character; PASS in the documents scenario: fine"
        );
        // On a tie, the check's own scenario comes first.
        let d2 = got("D2");
        assert_eq!((d2.len(), d2[0].scenario), (1, "documents"));
        assert_eq!(
            d2[0].detail,
            "FAIL in the documents scenario: own counter; FAIL in the mutation scenario: runs ahead"
        );
        let k1 = got("K1");
        assert_eq!((k1.len(), k1[0].verdict, k1[0].scenario), (1, Verdict::Fail, MUTATION));
        // Nothing from the mutation scenario: unchanged.
        let d6 = got("D6");
        assert_eq!((d6[0].verdict, d6[0].detail.as_str()), (Verdict::Skip, "no selectionRangeProvider"));
        assert_eq!(got("M1").len(), 1);
        // The ranking: a failure, an error, a pass, no evidence, a skip.
        let order = [Verdict::Fail, Verdict::Error, Verdict::Pass, Verdict::NotExercised, Verdict::Skip];
        assert!(order.windows(2).all(|w| rank(w[0]) > rank(w[1])));
        // A check only the mutation scenario judged keeps its verdict as it is.
        let mut runs = vec![scenario_run(MUTATION, vec![result(MUTATION, "D1", Verdict::Pass, "fine")])];
        combine_extended(&mut runs);
        assert_eq!((runs[0].results[0].scenario, runs[0].results[0].detail.as_str()), (MUTATION, "fine"));
    }

    #[test]
    fn k1_combines_both_scenarios_causes_and_keeps_its_own_methods() {
        use Verdict::{Error, Fail, NotExercised, Pass};
        let k1 = |scenario, verdict, causes: &[&str], methods: &[&'static str]| {
            let mut r = result(scenario, "K1", verdict, "");
            r.causes = causes.iter().map(|c| c.to_string()).collect();
            r.methods = methods.iter().copied().collect();
            r.mutation_failure = scenario == MUTATION && verdict == Fail;
            r
        };
        let (hover, rename) = ("textDocument/hover", "textDocument/rename");
        for (own, own_causes, theirs, their_causes, verdict, causes) in [
            // Whichever wins, and on a tie, both failures' methods.
            (Fail, vec![rename], Fail, vec![hover, rename], Fail, vec![hover, rename]),
            (Fail, vec![rename], Error, vec![], Fail, vec![rename]),
            (Pass, vec![], Fail, vec![hover], Fail, vec![hover]),
            (Error, vec![], Fail, vec![hover], Fail, vec![hover]),
            (Pass, vec![], NotExercised, vec![], Pass, vec![]),
        ] {
            let mut runs = vec![
                scenario_run("capabilities", vec![k1("capabilities", own, &own_causes, &[rename])]),
                scenario_run(MUTATION, vec![k1(MUTATION, theirs, &their_causes, &[])]),
            ];
            combine_extended(&mut runs);
            let r = &runs[0].results[0];
            assert_eq!(r.verdict, verdict);
            assert_eq!(Vec::from_iter(&r.causes), causes);
            assert_eq!(r.mutation_failure, theirs == Fail);
            assert_eq!(Vec::from_iter(r.methods.clone()), [rename], "{own:?} with {theirs:?}");
        }
    }

    #[test]
    fn an_isolated_case_reproduced_only_if_every_trouble_was_seen_again() {
        use Verdict::{Error, Fail, Pass};
        let t = |check: &str, verdict, what: &str| Trouble::new(0, check, verdict, what);
        let all = |_: &str| true;
        let main = [t("M2", Fail, "textDocument/hover"), t("M3", Fail, "documentSymbol of a")];
        let compare = |troubles: Vec<Trouble>, recovered: Vec<Trouble>, stopped: Option<&str>| {
            let alone = MutationSummary {
                troubles,
                recovered,
                stopped: stopped.map(String::from),
                ..MutationSummary::default()
            };
            compare_troubles(0, &main, &alone, &all)
        };
        let hover = "M2 FAIL in textDocument/hover";
        let symbols = "M3 FAIL in documentSymbol of a";
        // Each seen again, M2 in another request, and another trouble alone.
        let (reproduced, detail) = compare(
            vec![
                t("M2", Fail, "textDocument/foldingRange"),
                t("M3", Fail, "documentSymbol of a"),
                t("M2", Error, "textDocument/hover"),
            ],
            vec![],
            None,
        );
        assert_eq!(reproduced, Some(true));
        assert_eq!(
            detail,
            format!(
                "reproduced: {hover}, alone in textDocument/foldingRange; {symbols}; \
                 alone, also M2 ERROR in textDocument/hover"
            )
        );
        // M3 wasn't judged alone: no outcome for its probe, or an error.
        let unjudged = format!("{symbols} not judged alone: no stable baseline for documentSymbol of a");
        assert_eq!(
            compare(vec![t("M2", Fail, "textDocument/hover")], vec![], None),
            (None, format!("unknown: {hover} seen again; {unjudged}"))
        );
        let (reproduced, detail) =
            compare(vec![t("M2", Fail, "textDocument/hover"), t("M3", Error, "documentSymbol of a")], vec![], None);
        assert_eq!(reproduced, None);
        assert!(
            detail.ends_with(
                " not judged alone: documentSymbol of a was inconclusive; alone, also M3 ERROR in documentSymbol of a"
            ),
            "{detail}"
        );
        // A judged trouble not seen again decides it, whatever else is unknown.
        assert_eq!(
            compare(vec![], vec![], None),
            (Some(false), format!("not reproduced: {hover} not seen again; {unjudged}"))
        );
        // M3 judged: its probe passed alone.
        assert_eq!(
            compare(vec![t("M2", Fail, "textDocument/hover")], vec![t("M3", Pass, "documentSymbol of a")], None),
            (Some(false), format!("not reproduced: {symbols} not seen again; {hover} seen again"))
        );
        // A run that stopped judged nothing it didn't see.
        assert_eq!(
            compare(vec![t("M3", Fail, "documentSymbol of a")], vec![], Some("it exited")),
            (
                None,
                format!("unknown: {symbols} seen again; {hover} not judged alone: the isolated run stopped: it exited")
            )
        );
    }

    #[test]
    fn recovery_polls_double_to_two_seconds_and_stop_at_forty() {
        let ms = Duration::from_millis;
        // Each poll's replies read as it is sent: the schedule alone decides.
        let schedule = |bound: Duration| {
            let mut sent: Vec<Duration> = Vec::new();
            loop {
                match next_poll(sent.len() as u32, sent.last().copied().unwrap_or_default(), bound) {
                    NextPoll::Due(at) => sent.push(at),
                    end => return (sent, end),
                }
            }
        };
        let gaps = |sent: &[Duration]| sent.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();
        // A bound polling never reaches: 40 polls, and no 41st.
        let (sent, end) = schedule(Duration::from_secs(3600));
        assert_eq!((sent.len(), end), (40, NextPoll::Spent));
        assert_eq!(sent[0], Duration::ZERO);
        let mut expected = vec![ms(250), ms(500), ms(1000)];
        expected.resize(39, ms(2000));
        assert_eq!(gaps(&sent), expected);
        // The 40th poll is at 73.75 s; a 41st would be due at 75.75 s, inside
        // a 76 s bound, and still isn't sent.
        assert_eq!(sent[39], ms(73_750));
        assert_eq!(schedule(Duration::from_secs(76)), (sent.clone(), NextPoll::Spent));
        // A shorter bound stops polling first, and a poll due when it ends
        // isn't sent.
        assert_eq!(schedule(Duration::from_secs(3)), (vec![ms(0), ms(250), ms(750), ms(1750)], NextPoll::Deadline));
        assert_eq!(schedule(ms(1750)), (vec![ms(0), ms(250), ms(750)], NextPoll::Deadline));
        assert_eq!(schedule(ms(73_750)), (sent[..39].to_vec(), NextPoll::Deadline));
    }

    #[test]
    fn an_m2_trouble_names_up_to_three_methods() {
        assert_eq!(name_methods(&["a"]), "a");
        assert_eq!(name_methods(&["a", "b"]), "a and b");
        assert_eq!(name_methods(&["a", "b", "c"]), "a, b and c");
        assert_eq!(name_methods(&["a", "b", "c", "d", "e"]), "a, b, c and 2 more");
    }

    #[test]
    fn an_isolated_case_judges_m3_by_every_probe_the_main_run_failed() {
        use Verdict::{Error, Fail, Pass};
        let t = |case, check: &str, verdict, what: &str| Trouble::new(case, check, verdict, what);
        let all = |_: &str| true;
        let (pd, ds) = ("publishDiagnostics of a", "documentSymbol of a");
        // Alone, documentSymbol recovered and publishDiagnostics had no stable
        // baseline: a probe the main run failed was judged and recovered, so
        // the case isn't reproduced, whichever probe the main run listed first.
        let alone = MutationSummary { recovered: vec![t(1, "M3", Pass, ds)], ..MutationSummary::default() };
        for main in [[t(1, "M3", Fail, pd), t(1, "M3", Fail, ds)], [t(1, "M3", Fail, ds), t(1, "M3", Fail, pd)]] {
            let (reproduced, detail) = compare_troubles(1, &main, &alone, &all);
            assert_eq!(reproduced, Some(false), "{detail}");
        }
        // Another case's probes don't count.
        let main = [t(1, "M3", Fail, pd), t(2, "M3", Fail, ds)];
        assert_eq!(compare_troubles(1, &main, &alone, &all).0, None);
        // A trouble the isolated run saw in the main run's own probe is named
        // as seen there, though it also saw it in another first.
        let main = [t(1, "M3", Fail, pd), t(1, "M3", Fail, ds)];
        let alone = MutationSummary {
            troubles: vec![t(1, "M3", Fail, ds), t(1, "M3", Fail, pd)],
            ..MutationSummary::default()
        };
        assert_eq!(compare_troubles(1, &main, &alone, &all), (Some(true), format!("reproduced: M3 FAIL in {pd}")));
        // Or in the main run's later probe only: named there, not as elsewhere.
        let alone = MutationSummary { troubles: vec![t(1, "M3", Fail, ds)], ..MutationSummary::default() };
        assert_eq!(compare_troubles(1, &main, &alone, &all), (Some(true), format!("reproduced: M3 FAIL in {ds}")));
        // A recovery seen with evidence lspcheck may have missed is named so.
        let main = [t(1, "M3", Fail, pd)];
        let alone = MutationSummary { recovered: vec![t(1, "M3", Error, pd)], ..MutationSummary::default() };
        assert_eq!(
            compare_troubles(1, &main, &alone, &all),
            (None, format!("unknown: M3 FAIL in {pd} not judged alone: {pd} was inconclusive"))
        );
    }
}
