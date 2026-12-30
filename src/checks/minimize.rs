// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Experimental shortening of one isolated case. Only a matching observation
//! in the main run, isolation, a smaller trial and three fresh confirmations
//! earns a transcript. None of these extra sessions contributes a verdict.

use super::{
    Config, Encoding, Finish, Id, Isolate, MutationAsked, MutationSummary, Scenario, SeedDoc, Spot, StepOutcome,
    StepRequest, Verdict, codes, mutation, profile, run_session, session, transcript,
};
use serde::Serialize;
use std::collections::HashMap;
use std::process::ExitStatus;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const MAX_SESSIONS: usize = 16; // includes ordinary isolation
const CONFIRMATIONS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Setup {
    encoding: Encoding,
    sync: mutation::Sync,
    methods: Vec<&'static str>,
}

#[derive(Debug, Clone)]
pub(super) struct Request {
    pub(super) slot: usize,
    pub(super) method: &'static str,
    pub(super) spot: Option<Spot>,
    pub(super) query: String,
}

#[derive(Debug, Clone)]
pub(super) struct Batch {
    pub(super) step: usize,
    pub(super) requests: Vec<Request>,
}

#[derive(Debug, Clone)]
pub(super) struct Plan {
    pub(super) setup: Setup,
    pub(super) case: mutation::Case,
    pub(super) batches: Vec<Batch>,
}

// Step and slot always index the original plan, even after earlier steps
// or requests were removed. An exit is an observation during a batch, not
// proof that a particular edit caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Exit { step: usize, status: ExitStatus },
    Method { step: usize, slot: usize, method: &'static str },
}

impl Target {
    fn check(self) -> &'static str {
        match self {
            Self::Exit { .. } => "M1",
            Self::Method { .. } => "K1",
        }
    }

    fn step(self) -> usize {
        match self {
            Self::Exit { step, .. } | Self::Method { step, .. } => step,
        }
    }

    fn description(self) -> String {
        match self {
            Self::Exit { status, .. } => format!("exit with {}", session::describe_status(status)),
            Self::Method { method, slot, .. } => format!("MethodNotFound for {method} (request {})", slot + 1),
        }
    }

    fn matches(self, case: u64, m: &MutationSummary) -> bool {
        !m.trace.incomplete
            && !m.troubles.iter().any(|t| t.case == case && t.check() == "M2" && t.is_trouble())
            && m.trace.targets.contains(&(case, self))
            && m.troubles.iter().any(|t| t.case == case && t.check() == self.check() && t.verdict() == Verdict::Fail)
            && (matches!(self, Self::Exit { .. }) || m.stopped.is_none())
    }
}

/// Kept only until isolation ends. Only the ordinary isolated session
/// records the plan, so memory doesn't grow by a plan for every case.
#[derive(Debug, Clone, Default)]
pub(crate) struct Trace {
    setup: Option<Setup>,
    plan: Option<Plan>,
    written: usize,
    pending: HashMap<Id, Target>,
    targets: Vec<(u64, Target)>,
    pub(super) incomplete: bool,
}

impl Trace {
    pub(super) fn setup(
        &mut self,
        docs: &[SeedDoc],
        settings: &profile::Mutation,
        encoding: Encoding,
        sync: mutation::Sync,
        methods: &[&'static str],
    ) {
        if docs.iter().map(|d| &d.clean).eq(settings.seeds.iter().map(|s| &s.text)) {
            self.setup = Some(Setup { encoding, sync, methods: methods.to_vec() });
        }
    }

    pub(super) fn compatible(&self, setup: &Setup) -> bool {
        self.setup.as_ref() == Some(setup)
    }

    pub(super) fn begin(&mut self, case: &mutation::Case) {
        if let Some(setup) = self.setup.clone() {
            self.plan = Some(Plan { setup, case: case.clone(), batches: Vec::new() });
        }
    }

    pub(super) fn batch(
        &mut self,
        case: u64,
        step: usize,
        mut requests: Vec<Request>,
        asked: &[StepRequest],
        exit: Option<ExitStatus>,
    ) {
        self.written += asked.len();
        for (r, a) in requests.iter().zip(asked) {
            match a.outcome {
                StepOutcome::Answered(Some(codes::METHOD_NOT_FOUND)) => {
                    self.pending.insert(a.id.clone(), Target::Method { step, slot: r.slot, method: r.method });
                }
                StepOutcome::Answered(_) | StepOutcome::Gone => {}
                _ => self.incomplete = true,
            }
        }
        if let Some(status) = exit {
            if !requests.is_empty() {
                self.targets.push((case, Target::Exit { step, status }));
                // At least one attempt is needed to observe the exit. Count
                // only complete writes when deciding if the case shrank.
                requests.truncate(asked.len().max(1));
            }
        } else if asked.len() != requests.len() {
            self.incomplete = true;
        }
        if let Some(plan) = &mut self.plan {
            plan.batches.push(Batch { step, requests });
        }
    }

    // Only K1's unexcused replies get here. Intersect them with the timely
    // answers above, excluding late duplicates and recovery probes.
    pub(super) fn not_found(&mut self, case: u64, asked: &MutationAsked) {
        if let Some(target) = self.pending.remove(&asked.id) {
            self.targets.push((case, target));
        }
    }

    pub(super) fn finish(&mut self, f: &Finish) {
        self.pending.clear();
        self.incomplete |= f.incomplete_within(Duration::ZERO, Duration::MAX).is_some()
            || f.undecoded.is_some()
            || f.cut_short.is_some();
    }
}

// Compare steps first, then edits, then fully written step requests.
// The last count can vary when the server exits in the middle of a batch.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Size {
    steps: usize,
    edits: usize,
    requests: usize,
}

impl Size {
    fn reduced(self, written: usize, original: Self) -> Option<Self> {
        let observed = Self { requests: written, ..self };
        (observed < original).then_some(observed)
    }
}

impl Plan {
    fn size(&self) -> Size {
        Size {
            steps: self.batches.len(),
            edits: self.case.steps.iter().map(|s| s.mutations.len()).sum(),
            requests: self.batches.iter().map(|b| b.requests.len()).sum(),
        }
    }

    // Always project from the full plan. Successive projections would lose
    // the information needed to spot dependencies on an omitted edit.
    fn project(&self, mask: &Mask, clean: &[String], limit: usize, target: Target) -> Option<Plan> {
        let mut batches = self.batches.clone();
        if mask.one_request {
            for batch in &mut batches {
                if batch.step != target.step() {
                    batch.requests.clear();
                } else {
                    match target {
                        Target::Method { slot, .. } => batch.requests.retain(|r| r.slot == slot),
                        // Keep a batch to observe the exit before restoration.
                        Target::Exit { .. } => batch.requests.truncate(1),
                    }
                }
            }
        }
        let spots: Vec<_> = batches.iter().map(|b| b.requests.iter().filter_map(|r| r.spot).collect()).collect();
        let (case, moved) = mutation::reduce::project(&self.case, clean, &mask.edits, &spots, limit)?;
        batches.retain(|b| mask.edits[b.step].contains(&true));
        for (batch, spots) in batches.iter_mut().zip(moved) {
            for (place, spot) in batch.requests.iter_mut().filter_map(|r| r.spot.as_mut()).zip(spots) {
                *place = spot;
            }
        }
        Some(Plan { setup: self.setup.clone(), case, batches })
    }
}

#[derive(Clone)]
struct Mask {
    edits: Vec<Vec<bool>>,
    one_request: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    case: Option<u64>,
    check: Option<&'static str>,
    sessions: usize,
    original: Option<Size>,
    reduced: Option<Size>,
    pub detail: String,
    pub transcript: Option<String>,
}

impl Summary {
    pub(super) fn skipped(sessions: usize) -> Self {
        Self {
            case: None,
            check: None,
            sessions,
            original: None,
            reduced: None,
            transcript: None,
            detail: "minimization skipped: no matching M1 exit or K1 step request in isolation".into(),
        }
    }
}

pub(super) struct Search {
    isolate: Isolate,
    target: Target,
    original: Plan,
    original_size: Size,
}

impl Search {
    pub(super) fn select(
        main: &MutationSummary,
        alone: &mut MutationSummary,
        isolate: Isolate,
        judges: &impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let mut original = alone.trace.plan.take()?;
        if !main.trace.compatible(&original.setup) {
            return None;
        }
        let case = isolate.start.case;
        let &(_, target) = alone
            .trace
            .targets
            .iter()
            .find(|&&(k, t)| k == case && judges(t.check()) && t.matches(case, main) && t.matches(case, alone))?;
        // An exit may have prevented later planned changes from being sent.
        original.case.steps.truncate(original.batches.len());
        let original_size = Size { requests: alone.trace.written, ..original.size() };
        Some(Self { isolate, target, original, original_size })
    }

    async fn trial(
        &self,
        scenario: &'static Scenario,
        cfg: &Config,
        plan: &Arc<Plan>,
    ) -> Option<(Size, Vec<session::Event>)> {
        let isolate = Isolate { trial: Some(Arc::clone(plan)), ..self.isolate.clone() };
        let (run, _, events) = Box::pin(run_session(scenario, cfg, Some(isolate), None)).await;
        let m = run.mutation?;
        let size = plan.size().reduced(m.trace.written, self.original_size)?;
        (Instant::now() < self.isolate.run_deadline && self.target.matches(plan.case.index, &m))
            .then_some((size, events))
    }

    pub(super) async fn run(
        self,
        scenario: &'static Scenario,
        cfg: &Config,
        settings: &profile::Mutation,
        needed: Duration,
        sessions: usize,
    ) -> Summary {
        let case = self.original.case.index;
        let check = self.target.check();
        let original = self.original_size;
        let mut result = Summary {
            case: Some(case),
            check: Some(check),
            original: Some(original),
            reduced: None,
            sessions,
            transcript: None,
            detail: format!("case {case} ({check}): no smaller reproduction found"),
        };
        let room = || self.isolate.run_deadline.saturating_duration_since(Instant::now()) >= needed;
        let clean: Vec<_> = settings.seeds.iter().map(|s| s.text.clone()).collect();
        let mut mask = Mask {
            edits: self.original.case.steps.iter().map(|s| vec![true; s.mutations.len()]).collect(),
            one_request: false,
        };
        let mut best = None;
        let mut size = self.original.size();
        // Try the biggest omissions first. A request can depend on a dropped
        // edit, so try individual steps again after paring down requests.
        enum Drop {
            OtherSteps,
            Requests,
            Step(usize),
            Edit(usize, usize),
        }
        let mut drops = vec![Drop::OtherSteps, Drop::Requests];
        for (i, step) in self.original.case.steps.iter().enumerate() {
            if i != self.target.step() {
                drops.push(Drop::Step(i));
            }
            drops.extend((0..step.mutations.len()).map(|j| Drop::Edit(i, j)));
        }
        for drop in drops {
            if result.sessions >= MAX_SESSIONS - CONFIRMATIONS {
                break;
            }
            let mut next = mask.clone();
            match drop {
                Drop::OtherSteps => {
                    for (i, edits) in next.edits.iter_mut().enumerate() {
                        if i != self.target.step() {
                            edits.fill(false);
                        }
                    }
                }
                Drop::Requests => next.one_request = true,
                Drop::Step(i) => next.edits[i].fill(false),
                Drop::Edit(i, j) => {
                    next.edits[i][j] = false;
                    if !next.edits[i].contains(&true) {
                        continue;
                    }
                }
            }
            let Some(plan) = self.original.project(&next, &clean, settings.planner.max_document_bytes, self.target)
            else {
                continue;
            };
            if plan.size() == size {
                continue;
            }
            if !room() {
                result.detail = format!("case {case} ({check}): too little mutation time left for minimization");
                return result;
            }
            result.sessions += 1;
            let plan = Arc::new(plan);
            if self.trial(scenario, cfg, &plan).await.is_some() {
                size = plan.size();
                best = Some(plan);
                mask = next;
            }
        }
        let Some(best) = best else { return result };
        let mut events = Vec::new();
        for n in 1..=CONFIRMATIONS {
            if !room() {
                result.detail =
                    format!("case {case} ({check}): too little mutation time left to confirm a smaller case");
                return result;
            }
            result.sessions += 1;
            let Some((observed, confirmed)) = self.trial(scenario, cfg, &best).await else {
                result.detail =
                    format!("case {case} ({check}): could not confirm the smaller case in three fresh sessions");
                return result;
            };
            if n == CONFIRMATIONS {
                size = observed;
                events = confirmed;
            }
        }
        result.reduced = Some(size);
        result.detail = format!(
            "case {case} minimized ({check}, original step {}, {}): steps {} → {}, edits {} → {}, requests {} → {}. Confirmed three times.",
            self.target.step() + 1,
            self.target.description(),
            original.steps,
            size.steps,
            original.edits,
            size.edits,
            original.requests,
            size.requests
        );
        if let Some(dir) = &cfg.transcripts {
            let file = format!("mutation-case-{case}-minimized.jsonl");
            match transcript::write_new(&dir.join(&file), &events) {
                Ok(()) => result.transcript = Some(file),
                Err(e) => result.detail.push_str(&format!(". Could not save {file}: {e}")),
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::Trouble;

    const HOVER: &str = "textDocument/hover";

    fn request(slot: usize) -> Request {
        Request { slot, method: HOVER, spot: Some(Spot { line: 0, column: 0 }), query: String::new() }
    }

    fn asked(id: i64, outcome: StepOutcome) -> StepRequest {
        StepRequest {
            id: Id::int(id),
            method: HOVER,
            params: serde_json::Value::Null,
            case: Some(2),
            at: Duration::ZERO,
            deadline_at: Duration::from_secs(1),
            outcome,
        }
    }

    #[test]
    fn only_a_timely_unexcused_reply_on_the_original_request_matches() {
        let mut m = MutationSummary::default();
        m.troubles.push(Trouble::new(2, "K1", Verdict::Fail, HOVER));
        let answer = asked(7, StepOutcome::Answered(Some(codes::METHOD_NOT_FOUND)));
        m.trace.batch(2, 1, vec![request(3)], &[answer], None);
        let target = Target::Method { step: 1, slot: 3, method: HOVER };
        assert!(!target.matches(2, &m)); // K1 hasn't ruled out withdrawal yet.
        let mut a =
            MutationAsked { id: Id::int(8), method: HOVER, at: Duration::ZERO, case: Some(2), label: HOVER.into() };
        m.trace.not_found(2, &a);
        assert!(!target.matches(2, &m));
        a.id = Id::int(7);
        m.trace.not_found(2, &a);
        assert!(target.matches(2, &m));
        for other in [
            Target::Method { step: 0, slot: 3, method: HOVER },
            Target::Method { step: 1, slot: 1, method: HOVER },
            Target::Method { step: 1, slot: 3, method: "textDocument/definition" },
        ] {
            assert!(!other.matches(2, &m));
        }
        m.trace.batch(2, 2, vec![request(0)], &[asked(9, StepOutcome::Unanswered)], None);
        assert!(!target.matches(2, &m));
    }

    #[test]
    fn a_write_that_gets_through_only_during_confirmation_can_erase_the_saving() {
        // Isolation wrote one request on step 1 and none on step 2.
        // The candidate omits step 1's request and still attempts step 2's.
        let original = Size { steps: 2, edits: 2, requests: 1 };
        let plan = Size { steps: 2, edits: 2, requests: 1 };
        assert_eq!(plan.reduced(0, original).unwrap().requests, 0);
        assert_eq!(plan.reduced(1, original), None);
    }

    #[test]
    fn an_exit_counts_only_written_requests_and_needs_the_same_step_and_status() {
        let status = ExitStatus::default();
        for sent in 0..=3 {
            let mut m = MutationSummary::default();
            m.troubles.push(Trouble::new(2, "M1", Verdict::Fail, ""));
            m.trace.setup = Some(Setup { encoding: Encoding::Utf16, sync: mutation::Sync::Full, methods: vec![HOVER] });
            m.trace.begin(&mutation::Case { index: 2, steps: vec![] });
            let delivered: Vec<_> = (0..sent).map(|n| asked(n as i64, StepOutcome::Gone)).collect();
            m.trace.batch(2, 0, (0..4).map(request).collect(), &delivered, Some(status));
            assert_eq!(m.trace.written, sent);
            // Even when nothing got through, retain the observation attempt.
            assert_eq!(m.trace.plan.as_ref().unwrap().size().requests, sent.max(1));
            assert!((Target::Exit { step: 0, status }).matches(2, &m));
            assert!(!(Target::Exit { step: 1, status }).matches(2, &m));
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                assert!(!(Target::Exit { step: 0, status: ExitStatus::from_raw(5 << 8) }).matches(2, &m));
            }
        }
    }
}
