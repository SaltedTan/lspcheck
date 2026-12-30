// Copyright 2026 The lspcheck Authors.
// SPDX-License-Identifier: Apache-2.0

//! The portable format has a closed vocabulary. Keep the full report reader
//! permissive for comparisons between older releases.

use super::{Host, Mutation, Object, Report, Row, inputs, open_report};
use crate::checks::{Area, CATALOGUE, Verdict};
use crate::{metamodel, mutation, profile};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

const SCHEMA: &str = "lspcheck-baseline-v1";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Only these fields can leave the reference report. In particular, neither
/// the command nor any diagnostic is part of a baseline.
#[derive(Serialize, Deserialize)]
pub struct Baseline {
    schema: String,
    lspcheck: String,
    host: Object<Host>,
    inputs: Object<inputs::Inputs>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    mutation: Option<Object<Plan>>,
    results: Vec<Object<Row>>,
}

#[derive(Serialize, Deserialize)]
struct Plan {
    format: u32,
    seed: u64,
    cases: u64,
}

// A second name for the same file is an easy mistake when collecting repeats.
// Read the identity and contents from the same open file, including through links.
#[cfg(unix)]
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the file stays open for the call and the output buffer has the
    // type and size required by FileIdInfo.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

impl Baseline {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        Self::from_files(path, &[])
    }

    /// Confirm the reviewed run against each repeat before discarding
    /// private inputs. Keep only one repeat in memory at a time.
    pub fn from_files(path: &Path, confirmations: &[PathBuf]) -> Result<Self, String> {
        let mut seen = HashSet::new();
        let mut load = |path: &Path| {
            let file = open_report(path)?;
            if !confirmations.is_empty() {
                #[cfg(any(unix, windows))]
                let id = file_id(&file);
                #[cfg(not(any(unix, windows)))]
                let id = path.canonicalize();
                if !seen.insert(id.map_err(|e| e.to_string())?) {
                    return Err("use a separate report file for each run".into());
                }
            }
            reference_run(&std::io::read_to_string(file).map_err(|e| e.to_string())?)
        };
        let report = load(path)?;
        for (i, path) in confirmations.iter().enumerate() {
            load(path).and_then(|repeat| confirm(&report, &repeat)).map_err(|e| format!("--confirm {}: {e}", i + 1))?;
        }
        Ok(Self::project(report))
    }

    fn project(report: Report) -> Self {
        Self {
            schema: SCHEMA.into(),
            lspcheck: VERSION.into(),
            host: report.host.expect("validated host"),
            inputs: Object(report.inputs.and_then(|Object(h)| h.known).expect("validated settings")),
            mutation: report.mutation.map(|Object(m)| Object(Plan { format: m.format, seed: m.seed, cases: m.cases })),
            results: report.results,
        }
    }

    pub fn summary(&self) -> String {
        let failures: Vec<_> =
            self.results.iter().filter(|Object(r)| r.verdict == Verdict::Fail).map(|Object(r)| r.id.as_str()).collect();
        let count = self.results.len();
        let checks = if count == 1 { "check" } else { "checks" };
        let accepted = if failures.is_empty() { "none".into() } else { failures.join(", ") };
        format!("{count} {checks}, accepted failures: {accepted}")
    }

    fn parse(text: &str) -> Result<Report, String> {
        // Decode the original text first so duplicate fields can't disappear
        // into a map. A compact file must round-trip without dropping even a
        // nested field. Full reports, in contrast, can add unrelated fields.
        let Object(b): Object<Self> = serde_json::from_str(text).map_err(|_| "invalid portable baseline")?;
        let original: serde_json::Value = serde_json::from_str(text).map_err(|_| "invalid portable baseline")?;
        if original != serde_json::to_value(&b).expect("baseline serializes") {
            return Err("unexpected baseline field or unsorted evidence".into());
        }
        if !b.results.is_sorted_by_key(catalogue_order) {
            return Err("baseline checks must be in catalogue order".into());
        }
        let inputs = inputs::Header::validated(b.inputs.0, b.mutation.is_some())?;
        let report = Report {
            schema: b.schema,
            lspcheck: b.lspcheck,
            server: None,
            profile: None,
            host: Some(b.host),
            inputs: Some(Object(inputs)),
            mutation: b.mutation.map(|Object(m)| {
                Object(Mutation { format: m.format, seed: m.seed, cases: m.cases, cases_run: m.cases, stopped: None })
            }),
            results: b.results,
        };
        validate_common(&report)?;
        validate_reference(&report)?;
        Ok(report)
    }
}

fn reference_run(text: &str) -> Result<Report, String> {
    let mut report = full_report(text)?;
    validate_reference(&report)?;
    report.index()?;
    report.results.sort_by_key(catalogue_order);
    Ok(report)
}

// A regression comparison intentionally accepts improvements, including
// gained coverage and fewer causes. Repeats must agree in both directions.
fn confirm(reference: &Report, repeat: &Report) -> Result<(), String> {
    if reference.host != repeat.host {
        return Err("host differs".into());
    }
    if reference.plan() != repeat.plan() {
        return Err("mutation plan differs".into());
    }
    if reference.inputs != repeat.inputs {
        return Err("run settings differ".into());
    }
    if reference.server != repeat.server {
        return Err("server command differs".into());
    }
    if reference.profile != repeat.profile {
        return Err("profile path differs".into());
    }
    // Both runs have been validated and sorted in catalogue order.
    if !reference.rows().map(|r| &r.id).eq(repeat.rows().map(|r| &r.id)) {
        return Err("check selection differs".into());
    }
    for (a, b) in reference.rows().zip(repeat.rows()) {
        if a.verdict != b.verdict {
            return Err(format!("{} differs ({} vs {})", a.id, a.verdict.label(), b.verdict.label()));
        }
        if a.causes != b.causes {
            return Err(format!("{} failure causes differ", a.id));
        }
        if a.methods != b.methods {
            return Err("K1 method coverage differs".into());
        }
        if a.mutation_failure != b.mutation_failure {
            return Err("K1 mutation failure differs".into());
        }
    }
    Ok(())
}

pub(super) fn reference(text: &str) -> Result<Report, String> {
    #[derive(Deserialize)]
    struct Schema {
        schema: String,
    }
    // Keep the ordinary report path unchanged, including its diagnostics.
    Report::parse(text).or_else(|error| {
        if serde_json::from_str::<Object<Schema>>(text).is_ok_and(|Object(h)| h.schema == SCHEMA) {
            Baseline::parse(text)
        } else {
            Err(error)
        }
    })
}

fn catalogue_order(Object(row): &Object<Row>) -> Option<usize> {
    CATALOGUE.iter().position(|check| check.id == row.id)
}

pub(super) fn full_report(text: &str) -> Result<Report, String> {
    let report = Report::parse(text)?;
    serde_json::from_str::<UniqueKeys>(text).map_err(|_| "duplicate field or invalid JSON")?;
    validate_common(&report)?;
    Ok(report)
}

// Validate the catalogue before index() can name any ID in a diagnostic.
// A syntactically valid ID alone could contain arbitrary private text.
fn validate_common(report: &Report) -> Result<(), &'static str> {
    if report.lspcheck != VERSION {
        return Err("use a report and baseline made with this lspcheck version");
    }
    if !report.host.as_ref().is_some_and(|Object(h)| {
        matches!(h.os.as_str(), "linux" | "macos" | "windows") && matches!(h.arch.as_str(), "x86_64" | "aarch64")
    }) {
        return Err("missing or unrecognised host");
    }
    if report.inputs.as_ref().is_none_or(|Object(h)| h.known.is_none()) {
        return Err("missing or unsupported run settings");
    }
    if let Some(Object(m)) = &report.mutation
        && (m.format != mutation::FORMAT || !(1..=profile::MAX_CASES).contains(&m.cases))
    {
        return Err("invalid mutation plan");
    }
    for row in report.rows() {
        let check = CATALOGUE.iter().find(|c| c.id == row.id).ok_or("unknown check ID")?;
        if row.basis != check.basis {
            return Err("check basis differs from the catalogue");
        }
        // A skipped scenario or a failure to start can precede the plan.
        if check.area == Area::Mutation
            && report.mutation.is_none()
            && !matches!(row.verdict, Verdict::Skip | Verdict::Error)
        {
            return Err("mutation check without a mutation plan");
        }
        // K2 can only see a result for a request the client could send.
        // The full-report comparator accepts older codes in either direction.
        if row.id == "K2"
            && row.causes.iter().filter_map(|code| code.strip_prefix("result:")).any(|method| {
                metamodel::model()
                    .requests
                    .get(method)
                    .is_some_and(|r| r.message_direction == metamodel::Direction::ServerToClient)
            })
        {
            return Err("K2 result for a server-only request");
        }
    }
    Ok(())
}

fn validate_reference(report: &Report) -> Result<(), String> {
    if report.interrupted() {
        return Err("the reference mutation run was interrupted".into());
    }
    for row in report.rows() {
        if row.verdict == Verdict::Error {
            return Err(format!("{} reported ERROR. Resolve it before accepting a baseline.", row.id));
        }
        // A pre-method portable K1 row can still be read. New exports
        // need the failing methods, even when the input is an older report.
        let legacy_k1 = report.schema == SCHEMA && row.id == "K1" && row.methods.is_none();
        if row.verdict == Verdict::Fail
            && super::cause_validator(&row.id).is_some()
            && row.causes.is_empty()
            && !legacy_k1
        {
            return Err(format!("{} lacks failure causes. Rerun the reference server.", row.id));
        }
    }
    if !report.has_verdict() {
        return Err("the reference has no PASS or FAIL verdicts".into());
    }
    Ok(())
}

// Serde's derived reader detects duplicate known fields. Check keys in
// ignored data too, without retaining private values or decoding a value tree.
struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with distinct object keys")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        let mut names = HashSet::new();
        while let Some(name) = map.next_key::<String>()? {
            if !names.insert(name) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            map.next_value::<Self>()?;
        }
        Ok(self)
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::compare;
    use serde_json::{Value, json};

    fn report() -> Value {
        json!({
            "schema": crate::report::SCHEMA, "lspcheck": VERSION,
            "host":{"os":"linux","arch":"x86_64"},
            "server":["PRIVATE"],"profile":"PRIVATE",
            "inputs":{
                "format":1, "startup_timeout_ms":30000, "request_timeout_ms":10000,
                "exit_timeout_ms":std::time::Duration::MAX.as_millis(),
                "max_frame_bytes":67108864, "max_output_bytes":268435456, "large_document_mib":4,
                "descendant_allowlist":false,
                "mutation":{
                    "steps":2, "operators":["rename","fragment"], "max_document_bytes":65536,
                    "requests":["textDocument/hover"], "requests_per_step":4, "run_timeout_ms":3600000,
                    "probes":["publishDiagnostics"], "settle_timeout_ms":30000, "recovery_timeout_ms":20000,
                    "expect":"observe", "no_errors":false
                }
            },
            "mutation":{"format":1,"seed":u64::MAX,"cases":1,"cases_run":1,"stopped":null,
                "messages":{"first":["PRIVATE"]}},
            "results":[
                {"id":"J2","basis":"MUST","verdict":"fail","causes":["unsent-id","duplicate-reply"]},
                {"id":"L3","basis":"POLICY","verdict":"skip"},
                {"id":"L4","basis":"MUST","verdict":"not-exercised"}
            ]
        })
    }

    fn export(text: &str) -> Result<Baseline, String> {
        reference_run(text).map(Baseline::project)
    }

    fn project(doc: &Value) -> Value {
        json!(export(&doc.to_string()).unwrap())
    }

    fn check(baseline: &Value, current: &Value) -> Result<Value, String> {
        let before = reference(&baseline.to_string())?;
        let after = full_report(&current.to_string())?;
        compare(&before, &after, true).map(|c| json!(c))
    }

    #[test]
    fn confirmation_is_symmetric_and_ignores_order_and_prose() {
        let mut original = report();
        original["results"].as_array_mut().unwrap().push(json!({
            "id":"K1", "basis":"MUST", "verdict":"fail",
            "causes":["textDocument/hover"], "methods":["textDocument/hover","workspace/symbol"], "mutation_failure":false
        }));
        let read = |doc: &Value| reference_run(&doc.to_string()).unwrap();
        let a = read(&original);
        let mut reordered = original.clone();
        reordered["results"][0]["detail"] = json!("different times and examples");
        reordered["results"][0]["causes"].as_array_mut().unwrap().reverse();
        reordered["results"][3]["methods"].as_array_mut().unwrap().reverse();
        reordered["results"].as_array_mut().unwrap().reverse();
        confirm(&a, &read(&reordered)).unwrap();

        for (path, value, field) in [
            ("/server", json!(["PRIVATE2"]), "command"),
            ("/profile", json!("PRIVATE2"), "profile"),
            ("/host/arch", json!("aarch64"), "host"),
            ("/inputs/request_timeout_ms", json!(5000), "settings"),
            ("/inputs/mutation/steps", json!(1), "settings"),
            ("/mutation/seed", json!(1), "plan"),
            ("/results/0/causes", json!(["unsent-id"]), "J2 failure causes"),
            ("/results/1/verdict", json!("not-exercised"), "L3"),
            ("/results/2/verdict", json!("pass"), "L4"),
            ("/results/3/methods", json!(["textDocument/hover"]), "K1 method coverage"),
            ("/results/3/mutation_failure", json!(true), "K1 mutation"),
            ("/results", json!([original["results"][0]]), "selection"),
        ] {
            let mut changed = original.clone();
            *changed.pointer_mut(path).unwrap() = value;
            let b = read(&changed);
            for err in [confirm(&a, &b).unwrap_err(), confirm(&b, &a).unwrap_err()] {
                assert!(err.contains(field) && !err.contains("PRIVATE"), "{path}: {err}");
            }
        }
    }

    #[test]
    fn a_mutation_only_d1_cause_requires_a_matching_request_filter() {
        let mut doc = report();
        doc["results"][0] = json!({
            "id": "D1", "basis": "MUST", "verdict": "fail", "causes": ["textDocument/definition"]
        });
        assert!(export(&doc.to_string()).is_err());
        let mut compact = project(&report());
        compact["results"][0] = doc["results"][0].clone();
        assert!(check(&compact, &report()).is_err());
        // The documents scenario can still ask for symbols without a mutation request.
        doc["results"][0]["causes"] = json!(["textDocument/documentSymbol"]);
        assert!(export(&doc.to_string()).is_ok());
    }

    #[test]
    fn confirmation_rejects_both_gains_and_losses_of_failing_methods() {
        let mut doc = report();
        doc["inputs"]["mutation"]["requests"] = json!(["textDocument/definition"]);
        doc["results"][0] = json!({
            "id": "D1", "basis": "MUST", "verdict": "fail", "causes": ["textDocument/definition"]
        });
        let a = reference_run(&doc.to_string()).unwrap();
        doc["results"][0]["causes"] = json!(["textDocument/definition", "textDocument/publishDiagnostics"]);
        let b = reference_run(&doc.to_string()).unwrap();
        assert_eq!(compare(&a, &b, false).unwrap().status, 1);
        assert_eq!(compare(&b, &a, false).unwrap().status, 0);
        assert_eq!(confirm(&a, &b).unwrap_err(), "D1 failure causes differ");
        assert_eq!(confirm(&b, &a).unwrap_err(), "D1 failure causes differ");
    }

    #[test]
    fn only_public_fields_survive_in_catalogue_order() {
        let mut doc = report();
        let expected = project(&doc);
        assert_eq!(expected["mutation"], json!({"format":1, "seed":u64::MAX,"cases":1}));
        assert_eq!(expected["inputs"], doc["inputs"]);
        assert_eq!(expected["results"][0]["causes"], json!(["duplicate-reply", "unsent-id"]));
        assert_eq!(expected["results"][1], doc["results"][1]);
        assert_eq!(expected["results"][2], doc["results"][2]);
        assert!(!expected.to_string().contains("PRIVATE"));
        for path in ["", "/host", "/inputs", "/inputs/mutation", "/mutation", "/results/0"] {
            doc.pointer_mut(path).unwrap()["future"] = json!({"PRIVATE":[false, -1, 0.25, null]});
            assert_eq!(project(&doc), expected);
            let mut extra = expected.clone();
            extra.pointer_mut(path).unwrap()["future"] = json!("PRIVATE");
            assert!(!check(&extra, &doc).unwrap_err().contains("PRIVATE"), "{path}");
        }
        doc["results"].as_array_mut().unwrap().reverse();
        assert_eq!(project(&doc), expected);
        assert_eq!(check(&expected, &doc).unwrap()["status"], 0);
    }

    #[test]
    fn invalid_evidence_is_refused_without_echoing_input() {
        let baseline = project(&report());
        for (path, invalid) in [
            ("/host", Value::Null),
            ("/host/os", json!("PRIVATE")),
            ("/host/arch", json!("PRIVATE")),
            ("/lspcheck", json!("PRIVATE")),
            ("/inputs", Value::Null),
            ("/inputs/format", json!(2)),
            ("/inputs/mutation", Value::Null),
            ("/inputs/mutation/operators", json!(["PRIVATE"])),
            ("/inputs/mutation/requests", json!(["PRIVATE"])),
            ("/inputs/mutation/probes", json!(["PRIVATE"])),
            ("/inputs/mutation/expect", json!("PRIVATE")),
            ("/mutation/format", json!(2)),
            ("/mutation/cases", json!(profile::MAX_CASES + 1)),
            ("/mutation/seed", json!(-1)),
            ("/results/0/id", json!("PRIVATE7")),
            ("/results/0/basis", json!("POLICY")),
            ("/results/0/causes", json!(["PRIVATE"])),
            ("/results/0/causes", json!(["unsent-id", "unsent-id"])),
            ("/results/1", report()["results"][0].clone()),
        ] {
            let mut doc = report();
            let mut compact = baseline.clone();
            *doc.pointer_mut(path).unwrap() = invalid.clone();
            *compact.pointer_mut(path).unwrap() = invalid;
            for error in [
                export(&doc.to_string()).err().expect(path),
                check(&compact, &report()).expect_err(path),
                check(&baseline, &doc).expect_err(path),
            ] {
                assert!(!error.contains("PRIVATE"), "{path}: {error}");
            }
        }
    }

    fn plain_report() -> Value {
        let mut doc = report();
        doc["mutation"] = Value::Null;
        doc["inputs"]["mutation"] = Value::Null;
        doc["results"] = json!([{"id":"F1","basis":"MUST","verdict":"pass"}]);
        doc
    }

    #[test]
    fn k1_baselines_keep_only_validated_public_methods() {
        let mut doc = plain_report();
        let hover = "textDocument/hover";
        let rename = "textDocument/rename";
        doc["results"] = json!([{
            "id":"K1", "basis":"MUST", "verdict":"fail", "causes":[hover],
            "methods":[rename, hover], "detail":"PRIVATE"
        }]);
        let baseline = project(&doc);
        assert_eq!(baseline["results"][0]["methods"], json!([hover, rename]));
        assert!(!baseline.to_string().contains("PRIVATE"));
        assert_eq!(check(&baseline, &doc).unwrap()["status"], 0);
        let mut reordered = baseline.clone();
        reordered["results"][0]["methods"] = json!([rename, hover]);
        assert!(check(&reordered, &doc).is_err());
        for (field, value) in [
            ("methods", json!(null)),
            ("methods", json!([hover, hover])),
            ("methods", json!([hover, "PRIVATE"])),
            ("methods", json!([hover, "shutdown"])),
            ("methods", json!([rename])),
            ("mutation_failure", json!(true)),
            ("causes", json!(["PRIVATE"])),
            ("id", json!("L4")),
        ] {
            let mut bad = doc.clone();
            let mut compact = baseline.clone();
            bad["results"][0][field] = value.clone();
            compact["results"][0][field] = value;
            for err in [
                export(&bad.to_string()).err().expect(field),
                check(&compact, &doc).expect_err(field),
                check(&baseline, &bad).expect_err(field),
            ] {
                assert!(!err.contains("PRIVATE"), "{err}");
            }
        }
        doc["results"][0].as_object_mut().unwrap().remove("causes");
        assert!(export(&doc.to_string()).is_err());
        assert_eq!(check(&baseline, &doc).unwrap()["status"], 2);
    }

    #[test]
    fn k1_mutation_can_fail_on_a_method_absent_from_regular_coverage() {
        let mut doc = report();
        doc["results"] = json!([{
            "id":"K1", "basis":"MUST", "verdict":"fail",
            "methods":["workspace/symbol"], "causes":["textDocument/hover"], "mutation_failure":true
        }]);
        let baseline = project(&doc);
        assert_eq!(check(&baseline, &doc).unwrap()["status"], 0);
        doc["results"][0]["causes"] = json!(["textDocument/rename"]);
        let new = check(&baseline, &doc).unwrap();
        assert_eq!(new["status"], 1);
        assert_eq!(new["results"][0]["new_causes"], json!(["textDocument/rename"]));
    }

    #[test]
    fn only_skips_and_startup_errors_make_sense_without_a_mutation_plan() {
        for id in ["M1", "M2", "M3"] {
            let mut doc = plain_report();
            doc["results"].as_array_mut().unwrap().push(json!({"id":id,"basis":"POLICY","verdict":"skip"}));
            let baseline = project(&doc);
            assert_eq!(check(&baseline, &doc).unwrap()["status"], 0);
            for verdict in ["pass", "fail", "not-exercised"] {
                doc["results"][1]["verdict"] = json!(verdict);
                let mut invalid = baseline.clone();
                invalid["results"][1]["verdict"] = json!(verdict);
                assert!(export(&doc.to_string()).is_err(), "{id} {verdict}");
                assert!(check(&invalid, &plain_report()).is_err(), "{id} {verdict}");
                assert!(check(&baseline, &doc).is_err(), "{id} {verdict}");
            }
            doc["results"][1]["verdict"] = json!("error");
            assert!(export(&doc.to_string()).is_err());
            assert_eq!(check(&baseline, &doc).unwrap()["counts"]["error"], 1);
        }
    }

    #[test]
    fn a_server_request_cannot_produce_a_result_from_the_server() {
        let mut doc = plain_report();
        doc["results"][0] = json!({"id":"K2","basis":"MUST","verdict":"fail",
            "causes":["request:workspace/configuration","result:textDocument/hover"]});
        let baseline = project(&doc);
        assert_eq!(check(&baseline, &doc).unwrap()["status"], 0);
        doc["results"][0]["causes"] = json!(["result:workspace/configuration"]);
        let mut invalid = baseline.clone();
        invalid["results"] = doc["results"].clone();
        assert!(export(&doc.to_string()).is_err());
        assert!(check(&invalid, &doc).is_err());
        assert!(check(&baseline, &doc).is_err());
        // The full-report reader still accepts the older vocabulary.
        let full = Report::parse(&doc.to_string()).unwrap();
        assert_eq!(compare(&full, &full, true).unwrap().status, 0);
    }

    #[test]
    fn baselines_need_a_complete_run_and_failure_codes() {
        for (id, verdict) in [
            ("D1", "fail"),
            ("D3", "fail"),
            ("D4", "fail"),
            ("D5", "fail"),
            ("D6", "fail"),
            ("F1", "fail"),
            ("F1", "error"),
            ("F1", "skip"),
            ("J2", "fail"),
            ("J4", "fail"),
            ("J5", "fail"),
            ("K2", "fail"),
            ("L1", "fail"),
            ("L3", "fail"),
            ("L4", "fail"),
            ("L5", "fail"),
            ("L6", "fail"),
            ("L7", "fail"),
            ("R1", "fail"),
            ("R2", "fail"),
            ("R4", "fail"),
        ] {
            let basis = CATALOGUE.iter().find(|c| c.id == id).unwrap().basis;
            let row = json!({"id":id, "basis":basis, "verdict":verdict});
            let mut doc = plain_report();
            let mut compact = project(&doc);
            doc["results"][0] = row.clone();
            compact["results"][0] = row;
            let export_error = export(&doc.to_string()).err().expect("invalid reference");
            let read_error = check(&compact, &doc).expect_err("invalid portable baseline");
            assert_eq!(read_error, export_error, "{id} {verdict}");
            if verdict == "fail" {
                assert!(read_error.contains(&format!("{id} lacks failure causes")), "{read_error}");
            }
        }
        let mut doc = report();
        let baseline = project(&doc);
        doc["mutation"]["cases_run"] = json!(0);
        assert!(export(&doc.to_string()).is_err());
        assert_eq!(check(&baseline, &doc).unwrap()["status"], 2);
        let mut missing = baseline.clone();
        missing.as_object_mut().unwrap().remove("mutation");
        assert!(check(&missing, &report()).is_err());
        assert!(export(&baseline.to_string()).is_err());
    }

    #[test]
    fn rejects_duplicate_keys_even_in_ignored_objects() {
        let text = report().to_string();
        for duplicate in [r#""id":"J2","\u0069d":"J2""#, r#""id":"J2","extra":[{"x":1,"x":2}]"#] {
            let invalid = text.replace(r#""id":"J2""#, duplicate);
            assert!(export(&invalid).is_err());
        }
        let baseline = project(&report()).to_string();
        let duplicate = baseline.replace(r#""steps":2"#, r#""steps":2,"steps":2"#);
        assert!(reference(&duplicate).is_err());
    }

    #[test]
    fn portable_comparisons_keep_cause_coverage_and_settings_warnings() {
        let mut doc = report();
        let baseline = project(&doc);
        doc["host"] = json!({"os":"macos","arch":"aarch64"});
        doc["inputs"]["mutation"]["steps"] = json!(1);
        doc["results"][0]["causes"] = json!(["unsent-id"]);
        let known = check(&baseline, &doc).unwrap();
        assert_eq!(known["warnings"], json!(["host", "inputs.mutation.steps"]));
        assert_eq!(known["status"], 0);
        doc["host"] = json!({"os":"windows","arch":"x86_64"});
        doc["results"][0]["causes"] = json!(["unsent-id", "early-reply"]);
        let added = check(&baseline, &doc).unwrap();
        assert_eq!(added["status"], 1);
        assert_eq!(added["results"][0]["new_causes"], json!(["early-reply"]));
        doc["results"][0].as_object_mut().unwrap().remove("causes");
        let lost = check(&baseline, &doc).unwrap();
        assert_eq!(lost["status"], 2);
        assert_eq!(lost["results"][0]["change"], "lost");
        doc["mutation"]["seed"] = json!(7);
        assert!(check(&baseline, &doc).is_err());
    }
}
