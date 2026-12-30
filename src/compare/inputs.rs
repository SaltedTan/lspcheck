// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! The public subset of the effective configuration. Never serialize Config
//! itself: it contains the server command, arbitrary settings and source text.

use super::{Object, Warning};
use crate::{capabilities, checks::Config, mutation, profile};
use serde::{Deserialize, Serialize};

const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Inputs {
    format: u32,
    startup_timeout_ms: u128,
    request_timeout_ms: u128,
    exit_timeout_ms: u128,
    max_frame_bytes: u64,
    max_output_bytes: u64,
    large_document_mib: u64,
    descendant_allowlist: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    mutation: Option<Object<Mutation>>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Mutation {
    steps: u64,
    operators: Vec<String>,
    max_document_bytes: u64,
    requests: Vec<String>,
    requests_per_step: u64,
    run_timeout_ms: u128,
    probes: Vec<String>,
    settle_timeout_ms: u128,
    recovery_timeout_ms: u128,
    expect: String,
    no_errors: bool,
}

impl Inputs {
    pub(super) fn allows_mutation_request(&self, method: &str) -> bool {
        self.mutation.as_ref().is_some_and(|Object(m)| m.requests.iter().any(|r| r == method))
    }

    pub(crate) fn record(cfg: &Config, ran_mutation: bool) -> Self {
        let mutation = cfg.mutation.as_ref().filter(|_| ran_mutation).map(|m| {
            let requests = m.requests.clone().unwrap_or_else(capabilities::methods);
            // Requests run in profile order. Push diagnostics are observed
            // independently, so their position in the profile has no effect.
            let mut probes = m.recovery.probes.clone().unwrap_or_else(|| profile::Probe::ALL.to_vec());
            probes.sort_by_key(|probe| !probe.is_request());
            Object(Mutation {
                steps: m.planner.steps as u64,
                operators: m.planner.operators.iter().map(|op| op.name().to_owned()).collect(),
                max_document_bytes: m.planner.max_document_bytes as u64,
                requests: requests.into_iter().map(str::to_owned).collect(),
                requests_per_step: m.requests_per_step as u64,
                run_timeout_ms: m.run_timeout.as_millis(),
                probes: probes.iter().map(|p| p.name().to_owned()).collect(),
                settle_timeout_ms: m.settle_timeout(cfg.startup_timeout).as_millis(),
                recovery_timeout_ms: m.recovery_timeout(cfg.request_timeout).as_millis(),
                expect: match m.recovery.expect {
                    profile::Expect::Observe => "observe",
                    profile::Expect::Baseline => "baseline",
                }
                .into(),
                no_errors: m.recovery.no_errors,
            })
        });
        Self {
            format: FORMAT,
            startup_timeout_ms: cfg.startup_timeout.as_millis(),
            request_timeout_ms: cfg.request_timeout.as_millis(),
            exit_timeout_ms: cfg.exit_timeout.as_millis(),
            max_frame_bytes: cfg.max_body as u64,
            max_output_bytes: cfg.max_output as u64,
            large_document_mib: cfg.large_document_mib as u64,
            descendant_allowlist: !cfg.allowed_descendants.is_empty(),
            mutation,
        }
    }
}

impl Mutation {
    fn valid(&self) -> bool {
        fn selection(values: &[String], choices: &[&str]) -> bool {
            !values.is_empty()
                && values.len() <= choices.len()
                && values
                    .iter()
                    .enumerate()
                    .all(|(i, value)| choices.contains(&value.as_str()) && !values[..i].contains(value))
        }
        // The request filter is always a subsequence of K1's method table.
        let mut methods = capabilities::methods().into_iter();
        (1..=mutation::MAX_STEPS as u64).contains(&self.steps)
            && (1..=profile::MAX_REQUESTS_PER_STEP as u64).contains(&self.requests_per_step)
            && (1024..=profile::MAX_DOCUMENT_KIB as u64 * 1024).contains(&self.max_document_bytes)
            && self.max_document_bytes.is_multiple_of(1024)
            && self.run_timeout_ms <= profile::MAX_RUN_TIMEOUT.as_millis()
            && self.settle_timeout_ms <= profile::MAX_SETTLE_TIMEOUT.as_millis()
            && self.recovery_timeout_ms <= std::time::Duration::MAX.as_millis()
            && matches!(self.expect.as_str(), "observe" | "baseline")
            && selection(&self.operators, &mutation::Operator::ALL.map(mutation::Operator::name))
            && !self.requests.is_empty()
            && self.requests.iter().all(|request| methods.any(|method| method == request))
            && selection(&self.probes, &profile::Probe::ALL.map(profile::Probe::name))
            && self.probes.iter().rev().skip(1).all(|p| p != profile::Probe::PublishDiagnostics.name())
    }
}

// Read only the format on the first pass. Future formats may give familiar
// fields different types. Decode known inputs directly from the original
// JSON so duplicate fields can't be lost in a map.
#[derive(Deserialize, PartialEq)]
pub(super) struct Header {
    format: u32,
    #[serde(skip)]
    pub(super) known: Option<Inputs>,
}

impl Header {
    pub(super) fn read(&mut self, text: &str, ran_mutation: bool) -> Result<(), &'static str> {
        if self.format == 0 {
            return Err("invalid inputs format");
        }
        if self.format != FORMAT {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct Record {
            inputs: Object<Inputs>,
        }
        let record: Record = serde_json::from_str(text).map_err(|_| "invalid inputs record")?;
        *self = Self::validated(record.inputs.0, ran_mutation)?;
        Ok(())
    }

    pub(super) fn validated(inputs: Inputs, ran_mutation: bool) -> Result<Self, &'static str> {
        if inputs.format != FORMAT
            || inputs.large_document_mib == 0
            || [inputs.request_timeout_ms, inputs.startup_timeout_ms, inputs.exit_timeout_ms]
                .into_iter()
                .any(|ms| ms > std::time::Duration::MAX.as_millis())
            || inputs.mutation.is_some() != ran_mutation
            || inputs.mutation.as_ref().is_some_and(|Object(m)| !m.valid())
        {
            return Err("invalid inputs record");
        }
        Ok(Self { format: FORMAT, known: Some(inputs) })
    }
}

pub(super) fn warnings(
    before: Option<&Object<Header>>,
    after: Option<&Object<Header>>,
    l9_changed: bool,
    out: &mut Vec<Warning>,
) {
    if before.is_none() && after.is_none() {
        return;
    }
    fn known(Object(h): &Object<Header>) -> Option<&Inputs> {
        h.known.as_ref()
    }
    let (Some(a), Some(b)) = (before.and_then(known), after.and_then(known)) else {
        out.push(Warning::Inputs);
        return;
    };

    // Only compile-time field names reach stderr, Markdown or JSON.
    macro_rules! compare_fields {
        ($a:ident, $b:ident, $prefix:literal, $($field:ident),+ $(,)?) => {
            $(if $a.$field != $b.$field {
                out.push(Warning::Setting(concat!($prefix, stringify!($field))));
            })+
        };
    }
    compare_fields!(
        a,
        b,
        "inputs.",
        startup_timeout_ms,
        request_timeout_ms,
        exit_timeout_ms,
        max_frame_bytes,
        max_output_bytes,
        large_document_mib,
        descendant_allowlist
    );
    if l9_changed && a.descendant_allowlist && b.descendant_allowlist {
        // Equal presence doesn't establish equal names.
        out.push(Warning::Allowlist);
    }
    if let (Some(Object(x)), Some(Object(y))) = (&a.mutation, &b.mutation) {
        compare_fields!(
            x,
            y,
            "inputs.mutation.",
            steps,
            operators,
            max_document_bytes,
            requests,
            requests_per_step,
            run_timeout_ms,
            probes,
            settle_timeout_ms,
            recovery_timeout_ms,
            expect,
            no_errors
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Report, compare};
    use serde_json::{Value, json};

    fn report() -> Value {
        json!({
            "schema":"lspcheck-report-v1", "lspcheck":"1",
            "results":[{"id":"L9","basis":"POLICY","verdict":"pass"}],
            "mutation":{"format":1,"seed":1,"cases":1,"cases_run":1,"stopped":null},
            "inputs":{
                "format":1, "startup_timeout_ms":30000, "request_timeout_ms":10000, "exit_timeout_ms":5000,
                "max_frame_bytes":67108864, "max_output_bytes":268435456, "large_document_mib":4,
                "descendant_allowlist":false,
                "mutation":{
                    "steps":2, "operators":["rename","fragment"], "max_document_bytes":65536,
                    "requests":["textDocument/hover"], "requests_per_step":4, "run_timeout_ms":3600000,
                    "probes":["publishDiagnostics"], "settle_timeout_ms":30000, "recovery_timeout_ms":20000,
                    "expect":"observe", "no_errors":false
                }
            }
        })
    }

    fn parse(doc: &Value) -> Report {
        Report::parse(&doc.to_string()).unwrap()
    }

    #[test]
    fn every_difference_names_only_the_setting_and_preserves_status() {
        let old = parse(&report());
        for (path, value) in [
            ("startup_timeout_ms", json!(12345)),
            ("request_timeout_ms", json!(0)),
            ("exit_timeout_ms", json!(u64::MAX as u128 * 1000)),
            ("max_frame_bytes", json!(0)),
            ("max_output_bytes", json!(0)),
            ("large_document_mib", json!(1)),
            ("descendant_allowlist", json!(true)),
            ("mutation.steps", json!(1)),
            ("mutation.operators", json!(["fragment", "rename"])),
            ("mutation.max_document_bytes", json!(1024)),
            ("mutation.requests", json!(["textDocument/completion"])),
            ("mutation.requests_per_step", json!(1)),
            ("mutation.run_timeout_ms", json!(7200000)),
            ("mutation.probes", json!(["textDocument/diagnostic"])),
            ("mutation.settle_timeout_ms", json!(100)),
            ("mutation.recovery_timeout_ms", json!(123)),
            ("mutation.expect", json!("baseline")),
            ("mutation.no_errors", json!(true)),
        ] {
            let mut doc = report();
            *doc["inputs"].pointer_mut(&format!("/{}", path.replace('.', "/"))).unwrap() = value;
            let result = compare(&old, &parse(&doc), true).unwrap();
            assert_eq!(result.status, 0);
            assert_eq!(result.terminal(), "1 unchanged\n");
            let field = format!("inputs.{path}");
            assert_eq!(json!(result)["warnings"], json!([field]));
            assert_eq!(result.warnings().collect::<Vec<_>>(), [format!("{field} differs")]);
            assert!(result.markdown().contains(&format!("{field} differs")));
        }
    }

    #[test]
    fn missing_or_unsupported_settings_warn_once_without_masking_other_results() {
        let new = parse(&report());
        let mut doc = report();
        doc.as_object_mut().unwrap().remove("inputs");
        let old = parse(&doc);
        assert!(compare(&old, &old, false).unwrap().warnings.is_empty());
        assert!(compare(&new, &new, false).unwrap().warnings.is_empty());
        doc["inputs"] = json!({"format": 2, "mutation":"PRIVATE"});
        let future = parse(&doc);
        for (a, b) in [(&new, &old), (&old, &new), (&new, &future), (&future, &future), (&future, &old)] {
            let result = compare(a, b, false).unwrap();
            assert_eq!(json!(result)["warnings"], json!(["inputs"]));
            assert!(!result.markdown().contains("PRIVATE"));
            assert_eq!(result.status, 0);
        }
        doc["results"][0]["verdict"] = json!("fail");
        assert_eq!(compare(&new, &parse(&doc), true).unwrap().status, 1);
        doc["results"][0]["verdict"] = json!("skip");
        assert_eq!(compare(&new, &parse(&doc), true).unwrap().status, 2);
        doc["mutation"]["seed"] = json!(2);
        assert!(compare(&new, &parse(&doc), false).is_err());
    }

    #[test]
    fn malformed_settings_are_rejected_even_in_one_sided_comparisons() {
        for (path, value) in [
            ("/format", json!(0)),
            ("/format", json!("PRIVATE")),
            ("/large_document_mib", json!(0)),
            ("/exit_timeout_ms", json!(-1)),
            ("/startup_timeout_ms", json!(123.5)),
            ("/descendant_allowlist", json!(1)),
            ("/mutation", Value::Null),
            ("/mutation", json!([])),
            ("/mutation/steps", json!(0)),
            ("/mutation/operators", json!(["PRIVATE"])),
            ("/mutation/requests", json!(["textDocument/hover", "textDocument/hover"])),
            ("/mutation/requests", json!(["textDocument/completion", "textDocument/hover"])),
            ("/mutation/probes", json!([])),
            ("/mutation/probes", json!(["publishDiagnostics", "textDocument/foldingRange"])),
            ("/mutation/expect", json!("PRIVATE")),
            ("/mutation/no_errors", json!("PRIVATE")),
        ] {
            let mut doc = report();
            *doc["inputs"].pointer_mut(path).unwrap() = value;
            let error = Report::parse(&doc.to_string()).err().expect(path);
            assert!(!error.contains("PRIVATE"));
        }
        let text = report().to_string();
        for (from, to) in [
            (r#""inputs":{"#, r#""inputs":null,"inputs":{"#),
            (r#""format":1,"startup_timeout_ms""#, r#""format":2,"format":1,"startup_timeout_ms""#),
            (r#""steps":2"#, r#""steps":2,"steps":3"#),
            (r#""mutation":{"steps":2"#, r#""mutation":{"skip":2"#),
        ] {
            assert!(text.contains(from));
            assert!(Report::parse(&text.replace(from, to)).is_err());
        }
    }
}
