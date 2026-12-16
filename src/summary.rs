//! `publish --summary-result`: 판정 결과의 짧은 JSON(형식 v1, docs/config-format.md 10장).
//! Tekton result로 남기므로(단계당 약 4KB) 크기를 묶는다.
use crate::gatecalc::{Condition, ConditionStatus, GateResult};
use crate::model::{Metrics, NewCodeInfo, ScanResult};
use crate::settings::{Metric, Op};
use serde::{Serialize, Serializer};

/// 이 크기(바이트)를 넘으면 `metrics`를 뺀다.
pub const MAX_BYTES: usize = 3072;

#[derive(Serialize)]
struct Summary<'a> {
    v: u32,
    repo: &'a str,
    branch: Option<&'a str>,
    commit: &'a str,
    matched: Option<&'a str>,
    new_code: &'a NewCodeInfo,
    gate: &'static str,
    conditions: Vec<Cond>,
    metrics: Option<Values>,
    truncated: bool,
}

#[derive(Serialize)]
struct Cond {
    metric: Metric,
    op: Op,
    value: Num,
    actual: Option<Num>,
    status: ConditionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Serialize)]
struct Values {
    new_issues: Option<u64>,
    issues: u64,
    new_hotspots: Option<u64>,
    new_coverage: Option<Num>,
    coverage: Option<Num>,
    new_duplicated_lines: Option<Num>,
    duplicated_lines: Option<Num>,
}

/// 소수 넷째 자리까지 반올림하고, 정수면 정수로 쓴다.
#[derive(Clone, Copy)]
struct Num(f64);

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let r = (self.0 * 10_000.0).round() / 10_000.0;
        if r.fract() == 0.0 && r.abs() < 1e15 { s.serialize_i64(r as i64) } else { s.serialize_f64(r) }
    }
}

fn reason(c: &Condition, r: &ScanResult, default_branch: bool) -> Option<&'static str> {
    match c.status {
        ConditionStatus::Passed => None,
        ConditionStatus::Failed => c.actual.is_none().then_some("coverage_required_missing"),
        ConditionStatus::Skipped => Some(match c.metric {
            // 검토 라벨은 기본 브랜치에서만 읽는다.
            Metric::NewHotspotsReviewed if !default_branch => "not_default_branch",
            Metric::NewIssues | Metric::NewHotspotsReviewed | Metric::NewCoverage | Metric::NewDuplicatedLines
                if !r.new_code_measured => "new_code_unavailable",
            _ => "not_measured",
        }),
    }
}

fn values(m: &Metrics) -> Values {
    Values {
        new_issues: m.new_issues, issues: m.issues, new_hotspots: m.new_hotspots,
        new_coverage: m.new_coverage.map(Num), coverage: m.coverage.map(Num),
        new_duplicated_lines: m.new_duplicated_lines.map(Num), duplicated_lines: m.duplicated_lines.map(Num),
    }
}

/// 한 줄 JSON.
pub fn to_json(r: &ScanResult, repo: &str, gate: &GateResult, default_branch: bool) -> String {
    let mut s = Summary {
        v: 1, repo, branch: r.branch.as_deref(), commit: &r.commit, matched: r.matched.as_deref(), new_code: &r.new_code,
        gate: if gate.passed { "passed" } else { "failed" },
        conditions: gate.conditions.iter().map(|c| Cond {
            metric: c.metric, op: c.op, value: Num(c.value), actual: c.actual.map(Num), status: c.status,
            reason: reason(c, r, default_branch),
        }).collect(),
        metrics: Some(values(&r.metrics)),
        truncated: false,
    };
    let text = serde_json::to_string(&s).expect("요약 직렬화");
    if text.len() <= MAX_BYTES { return text; }
    s.metrics = None;
    s.truncated = true;
    serde_json::to_string(&s).expect("요약 직렬화")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gatecalc::evaluate;
    use crate::model::*;
    use crate::settings::{GateCondition, NewCodeMode};
    use serde_json::{json, Value};

    fn result() -> ScanResult {
        ScanResult {
            schema: SCHEMA, commit: "c".repeat(40), branch: Some("feature/x".into()), findings: vec![], clones: vec![],
            metrics: Metrics { new_issues: Some(7), issues: 40, new_hotspots: Some(1), duplicated_lines: Some(2.123_456), ..Default::default() },
            coverage_status: CoverageStatus::default(), unanalyzed: vec![],
            publish: PublishConfig { max_new_issues: 20, labels: vec![], issues: IssueMode::Summary },
            active_dirs: vec![], active_rules: vec![], gate_conditions: vec![], config_source: json!({}), new_hotspots: vec![],
            new_code_measured: true, coverage_required_missing: false, languages: Default::default(),
            matched: Some("feature/*".into()),
            new_code: NewCodeInfo { mode: NewCodeMode::MergeBase, base: Some("b".repeat(40)), target: Some("develop".into()) },
        }
    }

    fn cond(metric: Metric, op: Op, value: f64) -> GateCondition { GateCondition { metric, op, value } }

    fn run(r: &ScanResult, conds: &[GateCondition], default_branch: bool) -> Value {
        let s = to_json(r, "o/r", &evaluate(conds, &r.metrics, None, r.coverage_required_missing), default_branch);
        assert!(!s.contains('\n'));
        serde_json::from_str(&s).unwrap()
    }

    #[test]
    fn v1_shape() {
        let v = run(&result(), &[cond(Metric::NewIssues, Op::Gt, 5.0), cond(Metric::NewHotspotsReviewed, Op::Lt, 100.0)], false);
        assert_eq!(v, json!({
            "v": 1, "repo": "o/r", "branch": "feature/x", "commit": "c".repeat(40), "matched": "feature/*",
            "new_code": {"mode": "merge-base", "base": "b".repeat(40), "target": "develop"}, "gate": "failed",
            "conditions": [
                {"metric": "new_issues", "op": "gt", "value": 5, "actual": 7, "status": "failed"},
                {"metric": "new_hotspots_reviewed", "op": "lt", "value": 100, "actual": null, "status": "skipped", "reason": "not_default_branch"},
            ],
            "metrics": {"new_issues": 7, "issues": 40, "new_hotspots": 1, "new_coverage": null, "coverage": null,
                        "new_duplicated_lines": null, "duplicated_lines": 2.1235},
            "truncated": false,
        }));
    }

    #[test]
    fn reasons() {
        let conds = [cond(Metric::NewIssues, Op::Gt, 0.0), cond(Metric::NewHotspotsReviewed, Op::Lt, 100.0), cond(Metric::Coverage, Op::Lt, 80.0)];
        let of = |v: &Value| v["conditions"].as_array().unwrap().iter().map(|c| c["reason"].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>();
        let mut r = result();
        r.metrics = Metrics::default();
        r.new_code_measured = false;
        assert_eq!(of(&run(&r, &conds, true)), ["new_code_unavailable", "new_code_unavailable", "not_measured"]);
        assert_eq!(of(&run(&r, &conds, false)), ["new_code_unavailable", "not_default_branch", "not_measured"]);
        r.coverage_required_missing = true;
        let v = run(&r, &conds, true);
        assert_eq!((of(&v)[2].as_str(), v["conditions"][2]["status"].as_str()), ("coverage_required_missing", Some("failed")));
    }

    #[test]
    fn oversized_summary_drops_metrics_and_keeps_all_conditions() {
        let mut r = result();
        r.metrics = Metrics { new_coverage: Some(12.345_67), coverage: Some(12.345_67), new_duplicated_lines: Some(12.345_67), ..r.metrics };
        let all = [Metric::NewIssues, Metric::NewHotspotsReviewed, Metric::NewCoverage, Metric::NewDuplicatedLines, Metric::Issues, Metric::Coverage, Metric::DuplicatedLines]
            .map(|m| cond(m, Op::Lt, 99.1234));
        // 보통 크기에서는 조건이 모두 있어도 줄이지 않는다.
        let v = run(&r, &all, false);
        assert_eq!((v["truncated"].as_bool(), v["conditions"].as_array().unwrap().len()), (Some(false), 7));
        // 이름이 아주 길어도 Tekton 한도(약 4KB) 안에 든다.
        r.branch = Some("b".repeat(1800));
        r.matched = Some("m".repeat(255));
        r.new_code.target = Some("t".repeat(255));
        let v = run(&r, &all, false);
        assert_eq!((v["truncated"].as_bool(), v["metrics"].is_null(), v["conditions"].as_array().unwrap().len()), (Some(true), true, 7));
        assert!(v.to_string().len() < 4000, "{}", v.to_string().len());
    }
}
