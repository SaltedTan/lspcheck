// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! Compare saved verdicts by check ID. Two full reports may predate this
//! binary. Portable baselines require its version and catalogue.

mod baseline;
pub(crate) mod inputs;

pub use baseline::Baseline;

use crate::checks::{Basis, Verdict};
use crate::report::SCHEMA;
use crate::{capabilities, documents, metamodel};
use serde::de::{IntoDeserializer, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write};
use std::marker::PhantomData;
use std::path::Path;

// Serde accepts positional arrays for structs. Require an object, then
// delegate to the derived reader so it catches duplicate fields and skips
// unrelated values without buffering them or descending recursively.
#[derive(PartialEq, Serialize)]
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        d.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
struct Report {
    schema: String,
    lspcheck: String,
    server: Option<Vec<String>>,
    profile: Option<String>,
    host: Option<Object<Host>>,
    inputs: Option<Object<inputs::Header>>,
    mutation: Option<Object<Mutation>>,
    results: Vec<Object<Row>>,
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Host {
    os: String,
    arch: String,
}

#[derive(Deserialize)]
struct Mutation {
    format: u32,
    seed: u64,
    cases: u64,
    cases_run: u64,
    // The field must be present, even when its value is null.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    stopped: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Row {
    id: String,
    #[serde(deserialize_with = "label")]
    basis: Basis,
    #[serde(deserialize_with = "label")]
    verdict: Verdict,
    #[serde(default, deserialize_with = "causes", skip_serializing_if = "Vec::is_empty")]
    causes: Vec<String>,
    // Missing in older reports. An empty list means K1 judged no method.
    #[serde(default, deserialize_with = "methods", skip_serializing_if = "Option::is_none")]
    methods: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    mutation_failure: bool,
}

fn k1_method(name: &str) -> bool {
    static METHODS: std::sync::LazyLock<Vec<&str>> = std::sync::LazyLock::new(capabilities::methods);
    METHODS.contains(&name)
}

// The output can appear in CI logs and Markdown. Accept only public rule
// names and methods the check can judge, never report prose.
// A portable reference needs causes exactly when the check records them.
fn cause_validator(id: &str) -> Option<fn(&str) -> bool> {
    Some(match id {
        "D1" => |method| documents::is_position_method(method, true),
        "D3" | "D5" => |method| documents::is_position_method(method, false),
        "D4" => |code| {
            matches!(
                code,
                "closed:unanswered"
                    | "closed:server-lost"
                    | "disk:unanswered"
                    | "disk:server-lost"
                    | "missing:unanswered"
                    | "missing:server-lost"
                    | "plain:unanswered"
                    | "plain:server-lost"
            )
        },
        "D6" => |code| matches!(code, "entry-count" | "position-outside" | "parent-containment"),
        "F1" => |code| matches!(code, "stray-bytes" | "bad-header" | "invalid-json" | "truncated-body"),
        "J2" => |code| matches!(code, "duplicate-reply" | "early-reply" | "unsent-id"),
        "J4" => |code| {
            matches!(code, "plain:wrong-response" | "plain:unanswered" | "dollar:wrong-response" | "dollar:unanswered")
        },
        "J5" => |code| {
            matches!(
                code,
                "batch"
                    | "non-object"
                    | "jsonrpc"
                    | "method"
                    | "missing-method-or-id"
                    | "result-and-error"
                    | "missing-outcome"
                    | "error-code"
                    | "error-message"
                    | "params"
                    | "response-id-type"
                    | "response-id-range"
                    | "request-id-null"
                    | "request-id-type"
                    | "request-id-range"
            )
        },
        "K1" => k1_method,
        "K2" => |code| match code.split_once(':') {
            Some(("result", method)) => method != "shutdown" && metamodel::model().result(method).is_some(),
            Some((role @ ("request" | "notification"), method)) => {
                metamodel::model().server_params(method, role == "request").is_some()
            }
            _ => false,
        },
        "L1" => |code| matches!(code, "wrong-response" | "unanswered" | "notification-reply"),
        "L3" => |code| matches!(code, "initialize:wrong-response" | "initialize:unanswered" | "probe:unanswered"),
        "L4" => |code| matches!(code, "wrong-response" | "unanswered" | "premature-exit"),
        "L5" => |code| matches!(code, "wrong-response" | "unanswered"),
        "L6" | "L7" => |code| matches!(code, "wrong-status" | "still-running"),
        "R1" => |code| matches!(code, "wrong-response" | "server-exit" | "unanswered"),
        "R2" => |code| {
            matches!(
                code,
                "params:unexpected-result"
                    | "params:malformed-response"
                    | "params:server-exit"
                    | "params:unanswered"
                    | "probe:server-exit"
                    | "probe:unanswered"
            )
        },
        "R4" => |code| crate::checks::ODD_REQUEST_IDS.iter().any(|(_, name)| *name == code),
        _ => return None,
    })
}

impl Row {
    fn valid_causes(&self) -> bool {
        if self.causes.is_empty() {
            return true;
        }
        let Some(valid) = cause_validator(&self.id) else {
            return false;
        };
        if self.verdict != Verdict::Fail || !self.causes.iter().all(|code| valid(code)) {
            return false;
        }
        // Each request has one outcome. L1 and R1 can also have an
        // independent violation. R2 only probes after a valid error, and
        // D4, L3 and L4 stop at their first failure. L6 and L7 judge one exit each.
        let has = |code: &str| self.causes.iter().any(|c| c == code);
        match self.id.as_str() {
            "J4" => {
                !(has("plain:wrong-response") && has("plain:unanswered")
                    || has("dollar:wrong-response") && has("dollar:unanswered"))
            }
            "L1" => !(has("wrong-response") && has("unanswered")),
            "D4" | "L3" | "L4" | "L5" | "L6" | "L7" | "R2" => self.causes.len() == 1,
            "R1" => !(has("server-exit") && has("unanswered")),
            _ => true,
        }
    }
}

fn causes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let mut codes = Vec::<String>::deserialize(d)?;
    codes.sort_unstable();
    if codes.is_empty() || codes.windows(2).any(|w| w[0] == w[1]) {
        return Err(serde::de::Error::custom("expected distinct causes"));
    }
    Ok(codes)
}

fn methods<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let mut names = Vec::<String>::deserialize(d)?;
    names.sort_unstable();
    if names.windows(2).any(|w| w[0] == w[1]) || !names.iter().all(|s| k1_method(s)) {
        return Err(serde::de::Error::custom("expected distinct K1 methods"));
    }
    Ok(Some(names))
}

// A verdict or basis must be a string. Serde also accepts {"pass":null}
// for a unit variant when deserializing an enum directly from JSON.
fn label<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    T::deserialize(String::deserialize(d)?.into_deserializer())
}

fn valid_id(id: &str) -> bool {
    let number = id.trim_start_matches(|c: char| c.is_ascii_uppercase());
    number.len() < id.len()
        && !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|b| b.is_ascii_digit())
}

impl Report {
    fn parse(text: &str) -> Result<Self, String> {
        // Serde errors can quote arbitrary input, including server arguments.
        let Object(mut report): Object<Self> = serde_json::from_str(text).map_err(|e| {
            let problem = if e.is_data() { "invalid report field" } else { "invalid JSON" };
            format!("{problem} at line {}, column {}", e.line(), e.column())
        })?;
        if report.schema != SCHEMA {
            return Err(format!("expected schema {SCHEMA}"));
        }
        if report.lspcheck.trim().is_empty() {
            return Err("empty lspcheck version".into());
        }
        if report.results.is_empty() {
            return Err("empty results array".into());
        }
        if let Some(Object(m)) = &report.mutation
            && (m.cases == 0 || m.cases_run > m.cases)
        {
            return Err("invalid mutation case counts".into());
        }
        if let Some(Object(header)) = &mut report.inputs {
            header.read(text, report.mutation.is_some())?;
        }
        Ok(report)
    }

    fn has_verdict(&self) -> bool {
        self.rows().any(|row| matches!(row.verdict, Verdict::Pass | Verdict::Fail))
    }

    fn interrupted(&self) -> bool {
        // cases_run counts starts. Even the final case can be interrupted.
        self.mutation.as_ref().is_some_and(|Object(m)| m.cases_run < m.cases || m.stopped.is_some())
    }

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.results.iter().map(|Object(row)| row)
    }

    fn index(&self) -> Result<HashMap<&str, &Row>, String> {
        let mut rows = HashMap::new();
        for row in self.rows() {
            if !valid_id(&row.id) {
                return Err("invalid check ID".into());
            }
            if !row.valid_causes() || (row.id == "D1" && !row.causes.iter().all(|m| self.could_judge_position(m))) {
                return Err(format!("invalid failure causes for {}", row.id));
            }
            if row.mutation_failure && (row.id != "K1" || self.mutation.is_none() || row.causes.is_empty()) {
                return Err("invalid K1 mutation failure".into());
            }
            if let Some(methods) = &row.methods {
                // Mutation can expose failures outside the regular K1 probe.
                let consistent = match row.verdict {
                    Verdict::Pass => !methods.is_empty(),
                    Verdict::NotExercised => methods.is_empty(),
                    Verdict::Fail => {
                        row.mutation_failure || (!methods.is_empty() && row.causes.iter().all(|m| methods.contains(m)))
                    }
                    Verdict::Skip | Verdict::Error => false,
                };
                if row.id != "K1" || !consistent {
                    return Err("invalid K1 method coverage".into());
                }
            }
            if rows.insert(row.id.as_str(), row).is_some() {
                return Err(format!("duplicate check ID {}", row.id));
            }
        }
        Ok(rows)
    }

    // Documents and recovery probes are independent of the step request filter.
    // Only a mutation step can supply a position from any other allowed method.
    fn could_judge_position(&self, method: &str) -> bool {
        documents::is_position_method(method, false)
            || (self.mutation.is_some()
                && self
                    .inputs
                    .as_ref()
                    .and_then(|Object(h)| h.known.as_ref())
                    .is_none_or(|inputs| inputs.allows_mutation_request(method)))
    }

    fn plan(&self) -> Option<(u32, u64, u64)> {
        self.mutation.as_ref().map(|Object(m)| (m.format, m.seed, m.cases))
    }
}

// Declaration order is the order of the counts in the summary.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Change {
    Regression,
    NewFailure,
    Fixed,
    #[serde(rename = "known-failure")]
    Known,
    Error,
    Lost,
    Removed,
    Gained,
    Added,
    Changed,
    #[serde(rename = "unchanged")]
    Same,
}

impl Change {
    fn between(before: Option<Verdict>, after: Option<Verdict>) -> Self {
        use Verdict::*;
        match (before, after) {
            (None, None) => unreachable!("an ID must occur in at least one report"),
            (_, None) => Self::Removed,
            (_, Some(Error)) => Self::Error,
            (Some(Pass), Some(Fail)) => Self::Regression,
            (Some(Fail), Some(Fail)) => Self::Known,
            (_, Some(Fail)) => Self::NewFailure,
            (None, _) => Self::Added,
            (a, b) if a == b => Self::Same,
            (Some(Fail), Some(Pass)) => Self::Fixed,
            (_, Some(Pass)) => Self::Gained,
            (Some(Pass | Fail), _) => Self::Lost,
            _ => Self::Changed,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Regression => "regression",
            Self::NewFailure => "new failure",
            Self::Fixed => "fixed",
            Self::Known => "known failure",
            Self::Error => "error",
            Self::Lost => "lost",
            Self::Removed => "removed",
            Self::Gained => "gained",
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Same => "unchanged",
        }
    }

    fn count(self, n: usize) -> String {
        let plural = n > 1 && matches!(self, Self::Regression | Self::NewFailure | Self::Known | Self::Error);
        format!("{n} {}{}", self.label(), if plural { "s" } else { "" })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Warning {
    Server,
    Profile,
    Host,
    Inputs,
    #[serde(rename = "l9-allowlist")]
    Allowlist,
    Causes,
    #[serde(rename = "k1-methods")]
    Methods,
    #[serde(untagged)]
    Setting(&'static str),
}

impl Warning {
    fn label(&self) -> String {
        match self {
            Self::Server => "server command differs".into(),
            Self::Profile => "profile differs".into(),
            Self::Host => "host differs".into(),
            Self::Causes => "baseline lacks failure causes for a repeated failure. Rerun the reference server.".into(),
            Self::Methods => "cannot compare K1 method coverage because only one run recorded it".into(),
            Self::Inputs => {
                "cannot compare run settings because a record is missing or uses an unsupported format".into()
            }
            Self::Allowlist => "L9 changed with an allowlist in use. Check allow.descendants in both profiles.".into(),
            Self::Setting(field) => format!("{field} differs"),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Reason {
    NoVerdicts,
    MutationStopped,
    NoK1Methods,
    LostK1Methods,
}

#[derive(Serialize)]
struct IncompleteRun {
    side: &'static str,
    reason: Reason,
}

impl fmt::Display for IncompleteRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.reason {
            Reason::NoVerdicts => "has no PASS or FAIL verdicts",
            Reason::MutationStopped => "mutation run stopped early",
            Reason::NoK1Methods => "has no recorded K1 methods",
            Reason::LostK1Methods => "run did not recheck every K1 method in the baseline",
        };
        write!(f, "{} {reason}", self.side)
    }
}

#[derive(Serialize)]
struct Finding {
    id: String,
    basis: Basis,
    before: Option<Verdict>,
    after: Option<Verdict>,
    change: Change,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    new_causes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gained_methods: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lost_methods: Vec<String>,
}

impl Finding {
    fn methods_changed(&self) -> bool {
        !self.gained_methods.is_empty() || !self.lost_methods.is_empty()
    }

    fn compare_methods(&mut self, prior: &Row, current: &Row, warnings: &mut Vec<Warning>) {
        if matches!(prior.verdict, Verdict::Skip | Verdict::Error)
            || matches!(current.verdict, Verdict::Skip | Verdict::Error)
        {
            return;
        }
        if let (Some(before), Some(after)) = (&prior.methods, &current.methods) {
            self.gained_methods = difference(after, before);
            self.lost_methods = difference(before, after);
            if self.change == Change::Same && self.methods_changed() {
                self.change = Change::Changed;
            }
        } else if prior.methods.is_some() != current.methods.is_some() {
            warnings.push(Warning::Methods);
        }
        // An ordinary pass can only confirm fixes for known failures of
        // methods K1 judged again. Mutation samples can change or go unanswered.
        if self.change == Change::Fixed {
            let rechecked =
                current.methods.as_ref().is_some_and(|methods| prior.causes.iter().all(|m| methods.contains(m)));
            if prior.causes.is_empty() || prior.mutation_failure || !rechecked {
                self.change = Change::Changed;
            }
        }
    }

    fn explanation(&self) -> String {
        let mut notes = String::new();
        if !self.new_causes.is_empty() {
            let prefix = if self.before == Some(Verdict::Fail) { "new: " } else { "" };
            write!(notes, " ({prefix}{})", self.new_causes.join(", ")).unwrap();
        } else if self.change == Change::Lost && self.after == Some(Verdict::Fail) {
            notes.push_str(" (missing failure causes)");
        } else if self.change == Change::Changed
            && self.before == Some(Verdict::Fail)
            && self.after == Some(Verdict::Pass)
        {
            notes.push_str(" (could not verify a fix)");
        }
        for (direction, methods) in [("lost", &self.lost_methods), ("gained", &self.gained_methods)] {
            if !methods.is_empty() {
                write!(notes, " ({direction} coverage: {})", methods.join(", ")).unwrap();
            }
        }
        notes
    }
}

fn difference(current: &[String], prior: &[String]) -> Vec<String> {
    current.iter().filter(|s| !prior.contains(s)).cloned().collect()
}

/// Optional CI requirements. Neither changes the underlying check verdicts.
#[derive(Default, Serialize)]
pub struct Options {
    pub strict: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub require_k1_coverage: bool,
}

/// The comparison document. Only validated IDs and fixed vocabulary cross
/// this boundary. In particular, never copy a report's free-form details.
#[derive(Serialize)]
pub struct Comparison {
    schema: &'static str,
    #[serde(flatten)]
    options: Options,
    pub status: i32,
    incomplete: bool,
    warnings: Vec<Warning>,
    incomplete_runs: Vec<IncompleteRun>,
    counts: BTreeMap<Change, usize>,
    results: Vec<Finding>,
}

impl Comparison {
    pub fn warnings(&self) -> impl Iterator<Item = String> + '_ {
        self.warnings.iter().map(Warning::label)
    }

    fn totals(&self) -> String {
        self.counts.iter().map(|(change, &n)| change.count(n)).collect::<Vec<_>>().join(", ")
    }

    fn changes(&self) -> impl Iterator<Item = &Finding> {
        self.results.iter().filter(|r| !matches!(r.change, Change::Same | Change::Known) || r.methods_changed())
    }

    pub fn terminal(&self) -> String {
        let mut out = String::new();
        for issue in &self.incomplete_runs {
            writeln!(out, "INCOMPLETE  {issue}").unwrap();
        }
        for r in self.changes() {
            let added = if r.before.is_none() && r.change != Change::Added { " (added)" } else { "" };
            writeln!(
                out,
                "{:<11}  {:<3}  {:<6}  {} -> {}{added}{}",
                r.change.label().to_ascii_uppercase(),
                r.id,
                r.basis.label(),
                r.before.map_or("ABSENT", Verdict::label),
                r.after.map_or("ABSENT", Verdict::label),
                r.explanation()
            )
            .unwrap();
        }
        writeln!(out, "{}", self.totals()).unwrap();
        out
    }

    pub fn markdown(&self) -> String {
        let mode = match (self.options.strict, self.options.require_k1_coverage) {
            (false, false) => "",
            (true, false) => " (strict)",
            (false, true) => " (K1 coverage required)",
            (true, true) => " (strict, K1 coverage required)",
        };
        let mut out = format!("## lspcheck comparison{mode}\n\n**Exit {}** · {}\n", self.status, self.totals());
        if self.incomplete {
            out.push_str("\n**Coverage is incomplete.**\n");
        }
        if !self.incomplete_runs.is_empty() || !self.warnings.is_empty() {
            out.push('\n');
        }
        for issue in &self.incomplete_runs {
            writeln!(out, "- {issue}").unwrap();
        }
        for warning in self.warnings() {
            writeln!(out, "- Warning: {warning}").unwrap();
        }
        // Only validated IDs, rule names and enum labels reach the table.
        for (i, r) in self.changes().enumerate() {
            if i == 0 {
                out.push_str("\n| Check | Basis | Baseline | Current | Change |\n| --- | --- | --- | --- | --- |\n");
            }
            writeln!(
                out,
                "| {} | {} | {} | {} | {}{} |",
                r.id,
                r.basis.label(),
                r.before.map_or("ABSENT", Verdict::label),
                r.after.map_or("ABSENT", Verdict::label),
                r.change.label(),
                r.explanation()
            )
            .unwrap();
        }
        out
    }
}

fn compare_with_options(baseline: &Report, current: &Report, options: Options) -> Result<Comparison, String> {
    let old = baseline.index().map_err(|e| format!("baseline: {e}"))?;
    let new = current.index().map_err(|e| format!("current: {e}"))?;
    if baseline.lspcheck != current.lspcheck {
        return Err("lspcheck versions differ. Generate both reports with the same binary.".into());
    }
    if baseline.plan() != current.plan() {
        return Err("mutation plans differ. Use the same mutation format, seed and case count.".into());
    }

    let mut warnings = Vec::new();
    if baseline.schema == SCHEMA {
        if baseline.server != current.server {
            warnings.push(Warning::Server);
        }
        if baseline.profile != current.profile {
            warnings.push(Warning::Profile);
        }
    }
    if baseline.host != current.host {
        warnings.push(Warning::Host);
    }

    let l9_changed = old.get("L9").zip(new.get("L9")).is_some_and(|(a, b)| a.verdict != b.verdict);
    inputs::warnings(baseline.inputs.as_ref(), current.inputs.as_ref(), l9_changed, &mut warnings);

    let mut incomplete_runs = Vec::new();
    for (side, report, rows) in [("baseline", baseline, &old), ("current", current, &new)] {
        if !report.has_verdict() {
            incomplete_runs.push(IncompleteRun { side, reason: Reason::NoVerdicts });
        }
        if report.interrupted() {
            incomplete_runs.push(IncompleteRun { side, reason: Reason::MutationStopped });
        }
        if options.require_k1_coverage && rows.get("K1").and_then(|r| r.methods.as_ref()).is_none_or(Vec::is_empty) {
            incomplete_runs.push(IncompleteRun { side, reason: Reason::NoK1Methods });
        }
    }
    let mut results = Vec::new();
    let mut must_failed = false;
    let mut missing_baseline_causes = false;
    let mut counts = BTreeMap::new();
    let removed = baseline.rows().filter(|row| !new.contains_key(row.id.as_str()));
    for row in current.rows().chain(removed) {
        let before = old.get(row.id.as_str());
        if before.is_some_and(|b| b.basis != row.basis) {
            return Err(format!("the basis for {} differs between reports", row.id));
        }
        let after = new.get(row.id.as_str());
        let from = before.map(|r| r.verdict);
        let to = after.map(|r| r.verdict);
        let mut change = Change::between(from, to);
        let mut new_causes = Vec::new();
        if let Some(prior) = before.filter(|_| change == Change::Known) {
            let prior = &prior.causes;
            if prior.is_empty() {
                // Reports predating causes compare exactly as before.
                missing_baseline_causes |= !row.causes.is_empty();
            } else if row.causes.is_empty() {
                change = Change::Lost;
            } else {
                new_causes = difference(&row.causes, prior);
                if !new_causes.is_empty() {
                    change = Change::NewFailure;
                }
            }
        } else if matches!(change, Change::Regression | Change::NewFailure) {
            // No previous failure to subtract. Report every observed cause.
            new_causes = row.causes.clone();
        }
        let mut finding = Finding {
            id: row.id.clone(),
            basis: row.basis,
            before: from,
            after: to,
            change,
            new_causes,
            gained_methods: Vec::new(),
            lost_methods: Vec::new(),
        };
        if row.id == "K1"
            && let Some((prior, current)) = before.zip(after)
        {
            finding.compare_methods(prior, current, &mut warnings);
            // Keep the verdict transition. An empty or missing method list
            // already has its own reason above.
            if options.require_k1_coverage
                && !finding.lost_methods.is_empty()
                && current.methods.as_ref().is_some_and(|methods| !methods.is_empty())
            {
                incomplete_runs.push(IncompleteRun { side: "current", reason: Reason::LostK1Methods });
            }
        }
        *counts.entry(finding.change).or_insert(0) += 1;
        if matches!(finding.change, Change::Regression | Change::NewFailure) {
            must_failed |= row.basis == Basis::Must;
        }
        results.push(finding);
    }
    if missing_baseline_causes {
        warnings.push(Warning::Causes);
    }
    let incomplete = !incomplete_runs.is_empty()
        || [Change::Error, Change::Lost, Change::Removed].iter().any(|change| counts.contains_key(change));
    let failed = counts.contains_key(&Change::Regression) || counts.contains_key(&Change::NewFailure);
    // Match report::exit_code's precedence, counting only new failures.
    let status = if must_failed {
        1
    } else if incomplete {
        2
    } else if options.strict && failed {
        1
    } else {
        0
    };
    Ok(Comparison {
        schema: "lspcheck-comparison-v1",
        options,
        status,
        incomplete,
        warnings,
        incomplete_runs,
        counts,
        results,
    })
}

fn open_report(path: &Path) -> Result<std::fs::File, String> {
    if !path.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("expected a regular file".into());
    }
    std::fs::File::open(path).map_err(|e| e.to_string())
}

fn read(path: &Path) -> Result<String, String> {
    std::io::read_to_string(open_report(path)?).map_err(|e| e.to_string())
}

/// Read both inputs before emitting any comparison, even if only the last
/// row is incompatible. Only the reference may be a portable baseline.
pub fn files(baseline: &Path, current: &Path, strict: bool) -> Result<Comparison, String> {
    files_with_options(baseline, current, Options { strict, ..Options::default() })
}

/// Compare the same inputs as [`files`] with an explicit coverage policy.
pub fn files_with_options(baseline: &Path, current: &Path, options: Options) -> Result<Comparison, String> {
    let baseline = read(baseline).and_then(|s| baseline::reference(&s)).map_err(|e| format!("baseline: {e}"))?;
    let current = read(current)
        .and_then(|s| if baseline.schema == SCHEMA { Report::parse(&s) } else { baseline::full_report(&s) })
        .map_err(|e| format!("current: {e}"))?;
    compare_with_options(&baseline, &current, options)
}

#[cfg(test)]
fn compare(baseline: &Report, current: &Report, strict: bool) -> Result<Comparison, String> {
    compare_with_options(baseline, current, Options { strict, ..Options::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::*;
    use Verdict::{Fail, NotExercised, Pass, Skip};
    use serde_json::{Value, json};

    fn report(rows: &[(&str, Verdict)]) -> Report {
        let results: Vec<_> =
            rows.iter().map(|(id, verdict)| json!({"id": id, "basis": "MUST", "verdict": verdict})).collect();
        Report::parse(&json!({"schema": SCHEMA, "lspcheck": "0.6.0", "results": results}).to_string()).unwrap()
    }

    #[test]
    fn transitions_and_exit_status_for_each_basis() {
        let verdicts = [Some(Pass), Some(Fail), Some(Skip), Some(NotExercised), Some(Verdict::Error), None];
        // Baseline down, current across. No row exists for absent -> absent.
        let matrix: &[&[Change]] = &[
            &[Same, Regression, Lost, Lost, Change::Error, Removed],
            &[Fixed, Known, Lost, Lost, Change::Error, Removed],
            &[Gained, NewFailure, Same, Changed, Change::Error, Removed],
            &[Gained, NewFailure, Changed, Same, Change::Error, Removed],
            &[Gained, NewFailure, Changed, Changed, Change::Error, Removed],
            &[Added, NewFailure, Added, Added, Change::Error],
        ];
        for (before, &changes) in verdicts.into_iter().zip(matrix) {
            for (after, &expected) in verdicts.into_iter().zip(changes) {
                assert_eq!(Change::between(before, after), expected, "{before:?} -> {after:?}");
                for basis in [Basis::Must, Basis::Should, Basis::Policy] {
                    let with = |v: Option<Verdict>| {
                        // Keep both reports conclusive even when the test row is missing.
                        let mut r = report(&[("L4", Pass)]);
                        if let Some(verdict) = v {
                            r.results.push(Object(Row {
                                id: "ZZ12".into(),
                                basis,
                                verdict,
                                causes: Vec::new(),
                                methods: None,
                                mutation_failure: false,
                            }));
                        }
                        r
                    };
                    for strict in [false, true] {
                        let result = compare(&with(before), &with(after), strict).unwrap();
                        let status = match expected {
                            Regression | NewFailure if strict || basis == Basis::Must => 1,
                            Change::Error | Lost | Removed => 2,
                            _ => 0,
                        };
                        assert_eq!(result.status, status, "{before:?} -> {after:?}, {basis:?}, strict={strict}");
                        let doc = json!(result);
                        let name = expected.label().replace(' ', "-");
                        assert_eq!(
                            doc["results"][1],
                            json!({
                                "id": "ZZ12", "basis": basis, "before": before, "after": after, "change": name
                            })
                        );
                        assert_eq!(doc["counts"][&name], if expected == Same { 2 } else { 1 });
                        assert_eq!(doc["incomplete"], status == 2);
                        assert_eq!(doc["status"], status);
                        assert_eq!(doc["strict"], strict);
                        let md = result.markdown();
                        assert_eq!(md.contains("| ZZ12 |"), !matches!(expected, Same | Known));
                        assert_eq!(md.contains("Coverage is incomplete"), status == 2);
                    }
                }
            }
        }
    }

    #[test]
    fn first_failures_show_all_recorded_causes_even_without_a_previous_verdict() {
        let current = Report::parse(
            &json!({
                "schema": SCHEMA, "lspcheck": "0.6.0",
                "results": [
                    {"id":"L4", "basis":"MUST", "verdict":"pass"},
                    {"id":"J2", "basis":"MUST", "verdict":"fail", "detail":"PRIVATE",
                     "causes":["unsent-id", "duplicate-reply"]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        for prior in [Some(Pass), Some(Skip), Some(NotExercised), Some(Verdict::Error), None] {
            let mut before = report(&[("L4", Pass)]);
            if let Some(verdict) = prior {
                before.results.extend(report(&[("J2", verdict)]).results);
            }
            let result = compare(&before, &current, false).unwrap();
            assert_eq!(result.status, 1);
            assert_eq!(result.results[1].change, if prior == Some(Pass) { Regression } else { NewFailure });
            assert_eq!(json!(result)["results"][1]["new_causes"], json!(["duplicate-reply", "unsent-id"]));
            for text in [result.terminal(), result.markdown()] {
                assert!(text.contains("duplicate-reply, unsent-id") && !text.contains("PRIVATE"), "{text}");
            }
        }
    }

    #[test]
    fn cause_sets_are_optional_but_losing_recorded_evidence_is_incomplete() {
        let old = report(&[("J2", Fail), ("J5", Fail)]);
        let mut recorded = report(&[("J2", Fail), ("J5", Fail)]);
        recorded.results[0].0.causes = vec!["unsent-id".into(), "duplicate-reply".into()];
        recorded.results[1].0.causes = vec!["error-code".into()];

        let legacy = compare(&old, &old, true).unwrap();
        assert_eq!(legacy.status, 0);
        assert!(legacy.warnings.is_empty());
        let mixed = compare(&old, &recorded, true).unwrap();
        assert_eq!(mixed.status, 0);
        assert_eq!(json!(mixed)["warnings"], json!(["causes"]));
        assert!(json!(mixed)["results"][0].get("new_causes").is_none());
        assert!(mixed.markdown().contains("baseline lacks failure causes"));
        let lost = compare(&recorded, &old, false).unwrap();
        assert_eq!(lost.status, 2);
        assert!(lost.incomplete);
        assert_eq!(json!(lost)["counts"], json!({"lost": 2}));
        assert!(lost.terminal().contains("missing failure causes"));

        let mut current = report(&[("J2", Fail), ("J5", Fail)]);
        current.results[0].0.causes = vec!["duplicate-reply".into(), "unsent-id".into()];
        current.results[1].0.causes = vec!["error-code".into()];
        assert_eq!(compare(&recorded, &current, true).unwrap().status, 0);
        current.results[0].0.causes.push("early-reply".into());
        current.results[1].0.causes.clear();
        let mixed = compare(&recorded, &current, false).unwrap();
        assert_eq!(mixed.status, 1);
        assert!(mixed.incomplete);
        assert_eq!(json!(mixed)["results"][0]["new_causes"], json!(["early-reply"]));
    }

    #[test]
    fn only_distinct_public_causes_for_the_failing_check_are_accepted() {
        let read = |id, verdict, codes: Value| {
            let row = json!({"id": id, "basis": "MUST", "verdict": verdict, "causes": codes});
            let text = json!({"schema": SCHEMA, "lspcheck": "1", "results": [row]}).to_string();
            let report = Report::parse(&text)?;
            report.index().map(|_| ())
        };
        for (id, verdict, codes) in [
            ("D1", Fail, json!(["textDocument/completion"])),
            ("D1", Fail, json!(["textDocument/definition"])), // requires mutation
            ("D1", Fail, json!(["textDocument/hover\nprivate"])),
            ("D3", Fail, json!(["textDocument/documentColor"])),
            ("D5", Fail, json!(["textDocument/rangeFormatting"])),
            ("D5", Pass, json!(["textDocument/formatting"])),
            ("D4", Fail, json!(["closed:unanswered", "plain:unanswered"])),
            ("D4", Fail, json!(["disk:unanswered", "disk:server-lost"])),
            ("D4", Fail, json!(["private:unanswered"])),
            ("D4", Fail, json!(["closed:server-exit"])),
            ("D4", Verdict::Error, json!(["closed:server-lost"])),
            ("D6", Fail, json!(["entry-count", "private"])),
            ("F1", Fail, json!(["unsent-id"])),
            ("F1", Fail, json!(["bad-header", "private"])),
            ("F1", Fail, json!(["stray-bytes", "stray-bytes"])),
            ("F1", Pass, json!(["invalid-json"])),
            ("F1", Verdict::Error, json!(["truncated-body"])),
            ("J2", Pass, json!(["unsent-id"])),
            ("J2", Fail, json!([])),
            ("J2", Fail, json!(null)),
            ("J2", Fail, json!(["duplicate-reply", "unsent-id", "duplicate-reply"])),
            ("J2", Fail, json!([{"unsent-id":null}])),
            ("J2", Fail, json!(["private | text"])),
            ("J4", Fail, json!(["private:wrong-response"])),
            ("J4", Fail, json!(["plain:unanswered", "plain:wrong-response"])),
            ("J4", Fail, json!(["dollar:wrong-response", "dollar:unanswered"])),
            ("J5", Fail, json!(["duplicate-reply"])),
            ("K1", Fail, json!(["textDocument/hover at 1:1"])),
            ("K1", Fail, json!(["textDocument/hover\nprivate"])),
            ("K1", Fail, json!(["initialize"])),
            ("K2", Fail, json!(["notification:private"])),
            ("K2", Fail, json!(["request:window/logMessage"])),
            ("K2", Fail, json!(["result:shutdown"])),
            ("K2", Fail, json!(["result:textDocument/hover\nprivate"])),
            ("L1", Fail, json!(["wrong-response", "unanswered"])),
            ("L1", Fail, json!(["server-exit"])),
            ("L3", Fail, json!(["initialize:unanswered", "probe:unanswered"])),
            ("L3", Fail, json!(["probe:wrong-response"])),
            ("L3", Fail, json!(["unanswered\nprivate"])),
            ("L3", Pass, json!(["probe:unanswered"])),
            ("L4", Fail, json!(["wrong-response", "premature-exit"])),
            ("L4", Fail, json!(["server-exit"])),
            ("L4", Verdict::Error, json!(["unanswered"])),
            ("L5", Fail, json!(["server-exit"])),
            ("L5", Fail, json!(["wrong-response", "unanswered"])),
            ("L6", Fail, json!(["wrong-status", "still-running"])),
            ("L7", Fail, json!(["wrong-status", "still-running"])),
            ("L6", Fail, json!(["status 2"])),
            ("L7", Verdict::Error, json!(["still-running"])),
            ("R1", Fail, json!(["server-exit", "unanswered"])),
            ("R1", Fail, json!(["wrong-response\nprivate"])),
            ("R2", Fail, json!(["params:unexpected-result", "probe:server-exit"])),
            ("R2", Fail, json!(["probe:malformed-response"])),
            ("R2", Fail, json!(["private:server-exit"])),
            ("R4", Fail, json!(["7"])),
            ("R4", Fail, json!(["long-string", "private"])),
            ("R4", Pass, json!(["zero"])),
            ("R3", Fail, json!(["unanswered"])),
        ] {
            assert!(!read(id, verdict, codes).unwrap_err().contains("private"));
        }
        for id in ["D1", "D3", "D5"] {
            read(id, Fail, json!(["textDocument/diagnostic", "textDocument/formatting"])).unwrap();
        }
        for request in ["closed", "disk", "missing", "plain"] {
            for what in ["unanswered", "server-lost"] {
                read("D4", Fail, json!([format!("{request}:{what}")])).unwrap();
            }
        }
        for code in ["initialize:wrong-response", "initialize:unanswered", "probe:unanswered"] {
            read("L3", Fail, json!([code])).unwrap();
        }
        for code in ["wrong-response", "unanswered", "premature-exit"] {
            read("L4", Fail, json!([code])).unwrap();
        }
        for id in ["L6", "L7"] {
            read(id, Fail, json!(["wrong-status"])).unwrap();
            read(id, Fail, json!(["still-running"])).unwrap();
        }
        read("D6", Fail, json!(["entry-count", "position-outside", "parent-containment"])).unwrap();
        read("F1", Fail, json!(["stray-bytes", "bad-header", "invalid-json", "truncated-body"])).unwrap();
        read("J4", Fail, json!(["plain:unanswered", "dollar:wrong-response"])).unwrap();
        read("J4", Fail, json!(["dollar:unanswered", "plain:wrong-response"])).unwrap();
        read("K2", Fail, json!(["request:workspace/configuration", "result:textDocument/hover"])).unwrap();
        read("L1", Fail, json!(["notification-reply", "wrong-response"])).unwrap();
        read("L1", Fail, json!(["notification-reply", "unanswered"])).unwrap();
        read("R1", Fail, json!(["wrong-response", "server-exit"])).unwrap();
        read("R1", Fail, json!(["wrong-response", "unanswered"])).unwrap();
        read(
            "R4",
            Fail,
            json!([
                "zero",
                "minus-one",
                "max-integer",
                "min-integer",
                "empty-string",
                "long-string",
                "non-ascii-string",
                "numeric-string"
            ]),
        )
        .unwrap();
    }

    #[test]
    fn k1_compares_methods_by_name_even_when_counts_match_and_the_check_already_fails() {
        let k1 = |methods: &[&str], causes: &[&str]| {
            let mut r = report(&[("K1", Fail)]);
            r.results[0].0.methods = Some(methods.iter().map(|m| m.to_string()).collect());
            r.results[0].0.causes = causes.iter().map(|m| m.to_string()).collect();
            r
        };
        let (hover, completion, rename) = ("textDocument/hover", "textDocument/completion", "textDocument/rename");
        let before = k1(&[completion, hover], &[hover]);
        for new_failure in [false, true] {
            let mut causes = vec![hover];
            if new_failure {
                causes.push(rename);
            }
            let current = k1(&[hover, rename], &causes);
            let result = compare(&before, &current, true).unwrap();
            assert_eq!(result.status, i32::from(new_failure));
            assert!(!result.incomplete);
            let row = &json!(result)["results"][0];
            assert_eq!(row["lost_methods"], json!([completion]));
            assert_eq!(row["gained_methods"], json!([rename]));
            assert_eq!(row["change"], if new_failure { "new-failure" } else { "known-failure" });
            if new_failure {
                assert_eq!(row["new_causes"], json!([rename]));
            }
            for text in [result.terminal(), result.markdown()] {
                assert!(text.contains(completion) && text.contains(rename), "{text}");
            }
            let options = Options { strict: true, require_k1_coverage: true };
            let required = compare_with_options(&before, &current, options).unwrap();
            assert!(required.incomplete);
            assert_eq!(required.status, if new_failure { 1 } else { 2 });
            assert_eq!(&json!(required)["results"][0], row);
        }
    }

    #[test]
    fn required_k1_coverage_needs_evidence_on_both_sides() {
        let mut covered = report(&[("K1", Pass), ("L4", Pass)]);
        covered.results[0].0.methods = Some(vec!["textDocument/hover".into()]);
        let mut empty = report(&[("K1", NotExercised), ("L4", Pass)]);
        empty.results[0].0.methods = Some(vec![]);
        for missing in [
            report(&[("L4", Pass)]),
            report(&[("K1", Pass), ("L4", Pass)]), // legacy report
            report(&[("K1", Skip), ("L4", Pass)]),
            report(&[("K1", Verdict::Error), ("L4", Pass)]),
            empty,
        ] {
            for (a, b, side) in [(&missing, &covered, "baseline"), (&covered, &missing, "current")] {
                let options = Options { strict: false, require_k1_coverage: true };
                let result = compare_with_options(a, b, options).unwrap();
                assert_eq!(result.status, 2);
                assert!(result.incomplete);
                assert_eq!(json!(result)["incomplete_runs"], json!([{"side":side, "reason":"no-k1-methods"}]));
                assert!(result.terminal().contains(&format!("{side} has no recorded K1 methods")));
            }
        }
    }

    #[test]
    fn k1_distinguishes_missing_evidence_from_no_judged_methods() {
        let legacy = report(&[("K1", Pass), ("L4", Pass)]);
        let mut known = report(&[("K1", Pass), ("L4", Pass)]);
        known.results[0].0.methods = Some(vec!["workspace/symbol".into()]);
        assert_eq!(compare(&legacy, &legacy, true).unwrap().terminal(), "2 unchanged\n");
        for (a, b) in [(&known, &legacy), (&legacy, &known)] {
            let result = compare(a, b, false).unwrap();
            assert_eq!(result.status, 0);
            assert_eq!(json!(result)["warnings"], json!(["k1-methods"]));
            assert!(!result.terminal().contains("workspace/symbol"));
        }
        let mut none = report(&[("K1", NotExercised), ("L4", Pass)]);
        none.results[0].0.methods = Some(vec![]);
        let lost = compare(&known, &none, true).unwrap();
        assert_eq!(lost.status, 2);
        assert_eq!(lost.results[0].change, Lost);
        assert_eq!(lost.results[0].lost_methods, ["workspace/symbol"]);
        assert_eq!(compare(&none, &known, true).unwrap().results[0].change, Gained);
        for verdict in [Skip, Verdict::Error] {
            let unjudged = report(&[("K1", verdict), ("L4", Pass)]);
            let result = compare(&known, &unjudged, true).unwrap();
            assert!(result.warnings.is_empty() && !result.results[0].methods_changed());
            assert_eq!(result.status, 2);
        }
    }

    #[test]
    fn findings_follow_current_order_then_baseline_order() {
        let old = report(&[("A1", Skip), ("A2", Fail), ("A3", Pass), ("A4", Fail), ("A5", Pass)]);
        let new = report(&[("A5", Pass), ("A4", Pass), ("A3", Fail), ("A6", Fail), ("A7", Verdict::Error)]);
        let result = compare(&old, &new, false).unwrap();
        assert_eq!(result.status, 1);
        assert!(result.incomplete);
        assert!(result.markdown().contains("Coverage is incomplete"));
        let doc = json!(result);
        let ids: Vec<_> = doc["results"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["A5", "A4", "A3", "A6", "A7", "A1", "A2"]);
        let lines: Vec<_> =
            result.terminal().lines().map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(
            lines,
            [
                "FIXED A4 MUST FAIL -> PASS",
                "REGRESSION A3 MUST PASS -> FAIL",
                "NEW FAILURE A6 MUST ABSENT -> FAIL (added)",
                "ERROR A7 MUST ABSENT -> ERROR (added)",
                "REMOVED A1 MUST SKIP -> ABSENT",
                "REMOVED A2 MUST FAIL -> ABSENT",
                "1 regression, 1 new failure, 1 fixed, 1 error, 2 removed, 1 unchanged",
            ]
        );
        let reordered = report(&[("A5", Pass), ("A4", Fail), ("A3", Pass), ("A2", Fail), ("A1", Skip)]);
        let result = compare(&old, &reordered, true).unwrap();
        assert_eq!(result.terminal(), "2 known failures, 3 unchanged\n");
        assert!(!result.markdown().contains("| Check |"));
        assert_eq!(result.status, 0);
    }

    #[test]
    fn errors_take_precedence_over_strict_failures_but_a_new_must_failure_wins() {
        let mut old = report(&[("A1", Pass), ("A2", Fail)]);
        let mut new = report(&[("A1", Fail), ("A2", Verdict::Error)]);
        assert_eq!(compare(&old, &new, false).unwrap().status, 1);
        old.results[0].0.basis = Basis::Policy;
        new.results[0].0.basis = Basis::Policy;
        assert_eq!(compare(&old, &new, true).unwrap().status, 2);
        let empty = report(&[("A1", Skip)]);
        let pass = report(&[("A1", Pass)]);
        for (a, b, side) in [(&empty, &pass, "baseline"), (&pass, &empty, "current")] {
            let result = compare(a, b, false).unwrap();
            assert_eq!(result.status, 2);
            assert!(result.terminal().contains(&format!("{side} has no PASS or FAIL")));
            assert_eq!(json!(result)["incomplete_runs"], json!([{"side":side, "reason":"no-verdicts"}]));
        }
    }

    const VALID: &str =
        r#"{"schema":"lspcheck-report-v1","lspcheck":"1","results":[{"id":"F1","verdict":"pass","basis":"MUST"}]}"#;

    #[test]
    fn malformed_reports_and_ambiguous_fields_are_rejected_without_echoing_input() {
        for invalid in [
            VALID[..VALID.len() - 1].into(),
            format!("{VALID} {{}}"),
            VALID.replace("report-v1", "report-v2"),
            VALID.replace(r#""1""#, r#"" ""#),
            VALID.replace(r#""1""#, r#""1","lspcheck":"1""#),
            VALID.replace(r#""F1""#, r#""F1","\u0069d":"F2""#),
            VALID.replace(r#""pass""#, r#""fail","verdict":"pass""#),
            VALID.replace(r#""pass""#, r#"{"pass":null}"#),
            VALID.replace(r#""MUST""#, r#"{"MUST":null}"#),
            VALID.replace("pass", "PRIVATE"),
            VALID.replace("MUST", "PRIVATE"),
            VALID.replace("F1", "F1\\nPRIVATE"),
            VALID.replace(r#""id":"F1","#, ""),
            VALID.replace(r#"{"id":"F1","verdict":"pass","basis":"MUST"}"#, r#"["F1","MUST","pass"]"#),
            VALID.replace(r#"{"id":"F1","verdict":"pass","basis":"MUST"}"#, ""),
        ] {
            let error = Report::parse(&invalid).and_then(|r| r.index().map(|_| ())).expect_err(&invalid);
            assert!(!error.contains("PRIVATE"), "{error}");
        }
        for invalid in ["", "A", "x1", "L01", "L0", "1", "B-2", "A1B1", "Z９", "A1\n"] {
            assert!(!valid_id(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn incompatible_and_duplicate_rows_reject_the_whole_comparison() {
        let old = report(&[("A1", Pass), ("A2", Pass)]);
        let mut new = report(&[("A1", Fail), ("A2", Pass)]);
        new.results[1].0.basis = Basis::Should;
        assert!(compare(&old, &new, false).is_err());
        new.results[1].0.basis = Basis::Must;
        new.lspcheck = "0.7.0".into();
        assert!(compare(&old, &new, false).is_err());
        let dup = report(&[("A1", Pass), ("A1", Fail)]);
        assert!(compare(&old, &dup, false).is_err());
        assert!(compare(&dup, &old, false).is_err());
    }

    #[test]
    fn mutation_plan_and_completion_are_checked_on_both_sides() {
        let parse = |m: &Value| {
            let mut doc: Value = serde_json::from_str(VALID).unwrap();
            doc["mutation"] = m.clone();
            Report::parse(&doc.to_string())
        };
        let plan = json!({"seed":u64::MAX,"format":1,"cases":2,"cases_run":2,"stopped":null});
        let good = parse(&plan).unwrap();
        assert_eq!(compare(&good, &good, false).unwrap().status, 0);
        assert!(compare(&good, &parse(&Value::Null).unwrap(), false).is_err());
        for key in ["seed", "format", "cases", "cases_run", "stopped"] {
            let mut m = plan.clone();
            m.as_object_mut().unwrap().remove(key);
            assert!(parse(&m).is_err(), "{key}");
        }
        for (key, value) in [
            ("cases", json!(0)),
            ("cases_run", json!(3)),
            ("cases_run", json!(-1)),
            ("cases", json!(2.5)),
            ("format", json!(u64::MAX)),
            ("stopped", json!(false)),
        ] {
            let mut m = plan.clone();
            m[key] = value;
            assert!(parse(&m).is_err(), "{key}");
        }
        for key in ["seed", "format", "cases"] {
            let mut m = plan.clone();
            m[key] = json!(3);
            assert!(compare(&good, &parse(&m).unwrap(), false).is_err());
        }
        let mut m = plan;
        m["cases_run"] = json!(1);
        let partial = parse(&m).unwrap();
        m["cases_run"] = json!(2);
        m["stopped"] = json!("PRIVATE");
        let stopped = parse(&m).unwrap();
        for (a, b, side) in [(&good, &partial, "current"), (&stopped, &good, "baseline")] {
            let result = compare(a, b, false).unwrap();
            assert_eq!(result.status, 2);
            let doc = json!(result);
            assert_eq!(doc["incomplete_runs"], json!([{"side":side, "reason":"mutation-stopped"}]));
            assert!(result.markdown().contains(&format!("{side} mutation run stopped early")));
            assert!(!doc.to_string().contains("PRIVATE") && !result.markdown().contains("PRIVATE"));
        }
    }

    #[test]
    fn warnings_only_name_the_field_and_extra_data_is_ignored() {
        let old = Report::parse(VALID).unwrap();
        let mut doc: Value = serde_json::from_str(VALID).unwrap();
        doc["server"] = json!(["PRIVATE"]);
        doc["profile"] = json!("PRIVATE");
        doc["host"] = json!({"os":"PRIVATE","arch":"PRIVATE"});
        doc["results"][0]["detail"] = json!("PRIVATE");
        doc["other"] = json!([{"private":"PRIVATE"}]);
        let result = compare(&old, &Report::parse(&doc.to_string()).unwrap(), false).unwrap();
        assert_eq!(
            result.warnings().collect::<Vec<_>>(),
            ["server command differs", "profile differs", "host differs"]
        );
        assert_eq!(result.terminal(), "1 unchanged\n");
        assert_eq!(result.status, 0);
    }

    #[test]
    fn unused_fields_do_not_have_to_fit_the_json_decoder_depth_limit() {
        let deep = format!("{}null{}", "[".repeat(150), "]".repeat(150));
        let with_extra = VALID.replace(r#""id":"F1""#, &format!(r#""id":"F1","extra":{deep}"#));
        let old = Report::parse(VALID).unwrap();
        let new = Report::parse(&with_extra).unwrap();
        assert_eq!(compare(&old, &new, false).unwrap().terminal(), "1 unchanged\n");
    }
}
