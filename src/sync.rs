use crate::gitea::{Issue, IssueApi};
use crate::gatecalc::{self, GateResult};
use crate::model::{IssueMode, ScanResult};
use crate::render::{self, parse_issue_state, IssueState, RENDER_VERSION, SUMMARY_KEY};
use crate::track::track;
use anyhow::Result;
use std::collections::BTreeMap;

pub const IGNORED_LABEL: &str = "qualgate:ignored";
/// 항상 붙이고 이슈를 찾을 때 유일하게 쓰는 라벨. 설정의 라벨을 바꿔도 이슈를 잃지 않는다.
pub const BASE_LABEL: &str = "qualgate";
pub const SAFE_LABEL: &str = "qualgate:safe";

#[derive(Debug, Clone, PartialEq)]
pub struct PublishOutcome {
    pub gate: GateResult, pub report: Option<SyncReport>,
    /// 관리하는 품질 요약 이슈 번호(보고서를 붙일 곳). 동기화하지 않았거나 요약 이슈가 무시 표시면 없다.
    pub summary_issue: Option<u64>,
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct SyncReport { pub created: usize, pub updated: usize, pub closed: usize, pub reopened: usize, pub skipped: usize }

/// 요약 모드로 바뀌어 위반별 이슈를 닫을 때 남기는 말.
pub const SUMMARY_MODE_CLOSE: &str = "이슈를 요약 모드(`publish.issues = \"summary\"`)로 남기도록 바뀌어 위반별 이슈를 닫습니다. 위반 목록은 품질 요약 이슈에 첨부한 HTML 보고서에 있습니다.";

struct Existing { issue: Issue, state: IssueState }

fn apply_part(api: &mut dyn IssueApi, e: &Existing, title: &str, body: &str, rep: &mut SyncReport, items: &[crate::track::Item]) -> Result<()> {
    let t = track(items, &e.state.items);
    if !e.issue.open {
        api.edit_issue(e.issue.number, title, body, true)?;
        api.comment(e.issue.number, "같은 문제가 다시 발견되어 이슈를 다시 열었습니다.")?;
        rep.reopened += 1;
    } else if e.issue.title != title || e.state.items != items || e.state.v != RENDER_VERSION {
        // 링크에 커밋이 들어가 본문은 커밋마다 달라지므로 본문이 아니라 항목과 렌더 버전을 비교한다.
        api.edit_issue(e.issue.number, title, body, true)?;
        if !t.new_items.is_empty() || !t.gone.is_empty() {
            api.comment(e.issue.number, &format!("변경 사항: 신규 {}건, 해결 {}건", t.new_items.len(), t.gone.len()))?;
        }
        rep.updated += 1;
    }
    Ok(())
}

/// 요약 이슈 제목 날짜의 시간대(UTC 와의 차, 시간). `QUALGATE_TZ_OFFSET_HOURS`, 없으면 한국 9.
fn tz_offset_hours() -> i64 {
    std::env::var("QUALGATE_TZ_OFFSET_HOURS").ok().and_then(|v| v.trim().parse().ok()).filter(|h: &i64| (-14..=14).contains(h)).unwrap_or(9)
}

fn is_ignored(e: &Existing) -> bool { e.issue.labels.iter().any(|l| l == IGNORED_LABEL) }

fn close(api: &mut dyn IssueApi, e: &Existing, why: &str, rep: &mut SyncReport) -> Result<()> {
    // 먼저 닫는다. 닫기가 실패했는데 댓글만 남으면 다음 실행에서 댓글이 반복된다.
    // 닫은 뒤 댓글이 실패하면 오류를 돌려주지만 이슈는 이미 닫혀 다음 실행이 반복하지 않는다.
    api.edit_issue(e.issue.number, &e.issue.title, &e.issue.body, false)?;
    rep.closed += 1;
    api.comment(e.issue.number, why)?;
    Ok(())
}

fn sync_with_gate(api: &mut dyn IssueApi, r: &ScanResult, base_url: &str, repo: &str, gate: &GateResult, issues: Vec<Issue>) -> Result<(SyncReport, Option<u64>)> {
    let mut labels = vec![BASE_LABEL.to_string()];
    for l in &r.publish.labels {
        if !labels.contains(l) { labels.push(l.clone()); }
    }
    let labels = &labels;
    for l in labels.iter().filter(|l| l.as_str() != BASE_LABEL) { api.ensure_label(l)?; }
    api.ensure_label(IGNORED_LABEL)?;

    let mut existing: BTreeMap<String, Vec<Existing>> = BTreeMap::new();
    for issue in issues {
        // 상태 주석이 없는 이슈는 사람이 만든 것이므로 건드리지 않는다.
        let Some(state) = parse_issue_state(&issue.title, &issue.body) else { continue };
        existing.entry(state.key.clone()).or_default().push(Existing { issue, state });
    }
    for v in existing.values_mut() { v.sort_by_key(|e| e.state.part); }

    let mut rep = SyncReport::default();
    let detail = r.publish.issues == IssueMode::Detail;
    // 요약 모드는 위반별 이슈를 만들지 않는다 - 요약 이슈 하나와 첨부 보고서뿐이다.
    let mut desired = if detail { render::desired(r, base_url, repo) } else { vec![] };
    desired.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.key.cmp(&b.key)));
    let mut created_groups = 0usize;

    for d in &desired {
        let cur = existing.remove(&d.key).unwrap_or_default();
        if cur.iter().any(is_ignored) { continue; }
        // A reviewed hotspot issue is owned by the reviewer until its finding disappears.
        if cur.iter().any(|e| e.issue.labels.iter().any(|l| l == SAFE_LABEL)) { continue; }
        if cur.is_empty() {
            if created_groups >= r.publish.max_new_issues { rep.skipped += 1; continue; }
            created_groups += 1;
        }
        for (i, p) in d.parts.iter().enumerate() {
            match cur.get(i) {
                Some(e) => apply_part(api, e, &p.title, &p.body, &mut rep, &p.items)?,
                None => { api.create_issue(&p.title, &p.body, labels)?; rep.created += 1; }
            }
        }
        // 분석하지 못한 파일의 항목이 이 그룹에 있으면 남는 파트를 닫지 않는다.
        let blocked = cur.iter().flat_map(|e| e.state.items.iter())
            .chain(d.parts.iter().flat_map(|p| p.items.iter()))
            .any(|i| r.unanalyzed.contains(&i.file));
        if blocked { continue; }
        for e in cur.iter().skip(d.parts.len()) {
            if e.issue.open {
                close(api, e, &format!("커밋 `{}`에서 항목이 줄어 이 파트가 더 필요하지 않아 이슈를 닫습니다.", r.commit), &mut rep)?;
            }
        }
    }

    let summary_existing = existing.remove(SUMMARY_KEY);
    for group in existing.values() {
        if !detail {
            // 검토 라벨(safe)이 붙은 핫스팟 이슈는 게이트의 검토율에 쓰이므로 남긴다.
            if group.iter().any(is_ignored) || group.iter().any(|e| e.issue.labels.iter().any(|l| l == SAFE_LABEL)) { continue; }
            for e in group.iter().filter(|e| e.issue.open) { close(api, e, SUMMARY_MODE_CLOSE, &mut rep)?; }
            continue;
        }
        let blocked = group.iter().flat_map(|e| e.state.items.iter()).any(|i| r.unanalyzed.contains(&i.file));
        if blocked || group.iter().any(is_ignored) { continue; }
        let excluded = group.iter().flat_map(|e| e.state.items.iter()).all(|i| !r.active_rules.contains(&i.rule));
        for e in group.iter().filter(|e| e.issue.open) {
            let reason = if excluded {
                format!("커밋 `{}`에서 사용 중인 룰셋에서 제외되어 이슈를 닫습니다.", r.commit)
            } else {
                format!("커밋 `{}`에서 더 이상 발견되지 않아 이슈를 닫습니다.", r.commit)
            };
            close(api, e, &reason, &mut rep)?;
        }
    }

    let summary_ignored = summary_existing.as_ref().is_some_and(|v| v.iter().any(is_ignored));
    let mut summary_issue = None;
    if !summary_ignored {
        let (title, body) = render::summary(r, rep.skipped, gate, &render::summary_date(std::time::SystemTime::now(), tz_offset_hours()));
        // 빌드(커밋)마다 새 요약 이슈다. 같은 커밋을 다시 돌리면 그 커밋의 열린 요약을 고쳐 쓴다.
        let tag = render::commit_tag(&r.commit);
        let open: Vec<&Existing> = summary_existing.iter().flatten().filter(|e| e.issue.open).collect();
        let number = match open.iter().find(|e| e.issue.title.contains(&tag)) {
            Some(e) if e.issue.title == title && render::same_except_commit(&e.issue.body, &body) => e.issue.number,
            Some(e) => { api.edit_issue(e.issue.number, &title, &body, true)?; rep.updated += 1; e.issue.number }
            None => { rep.created += 1; api.create_issue(&title, &body, labels)? }
        };
        summary_issue = Some(number);
        // 열린 요약은 지금 것 하나만 둔다 - 이전 빌드의 요약은 닫는다(이력으로 남는다).
        for e in open.iter().filter(|e| e.issue.number != number) {
            close(api, e, &format!("새 빌드(커밋 `{}`)의 요약 #{number}(으)로 넘어가 이 요약을 닫습니다.", tag.trim_matches(['[', ']'])), &mut rep)?;
        }
    }
    Ok((rep, summary_issue))
}

/// Publishes issue state and evaluates configured quality gates. A safe label marks
/// currently matching hotspot items as reviewed; it never changes their issue body.
pub fn publish(api: &mut dyn IssueApi, r: &ScanResult, base_url: &str, repo: &str, sync_issues: bool) -> Result<PublishOutcome> {
    if !sync_issues {
        let gate = gatecalc::evaluate(&r.gate_conditions, &r.metrics, None, r.coverage_required_missing);
        return Ok(PublishOutcome { gate, report: None, summary_issue: None });
    }

    api.ensure_label(BASE_LABEL)?;
    let issues = api.list_issues(BASE_LABEL)?;
    let mut reviewed = std::collections::BTreeSet::new();
    let hotspot_items: Vec<_> = r.new_hotspots.iter().map(render::item_of).collect();
    for issue in &issues {
        if !issue.labels.iter().any(|l| l == SAFE_LABEL) { continue; }
        let Some(state) = parse_issue_state(&issue.title, &issue.body) else { continue };
        if !r.new_hotspots.iter().any(|f| render::rule_key(&f.rule, &f.file) == state.key) { continue; }
        for (current, _) in track(&hotspot_items, &state.items).matched {
            reviewed.insert(current);
        }
    }
    let pct = r.metrics.new_hotspots.map(|n| gatecalc::hotspots_reviewed_pct(n, (reviewed.len() as u64).min(n)));
    let gate = gatecalc::evaluate(&r.gate_conditions, &r.metrics, pct, r.coverage_required_missing);
    let (report, summary_issue) = sync_with_gate(api, r, base_url, repo, &gate, issues)?;
    Ok(PublishOutcome { gate, report: Some(report), summary_issue })
}

/// 보고서 파일(이름, 내용)을 요약 이슈에 붙이고, 전에 붙인 보고서(`*-analysis-report.html`)는 뗀다.
/// 새것을 다 올린 뒤에 옛것을 지운다 - 올리기가 실패해도 이슈에 보고서가 하나도 없는 때가 없게. 올린 수를 돌려준다.
pub fn attach_reports(api: &mut dyn IssueApi, number: u64, files: &[(String, Vec<u8>)]) -> Result<usize> {
    if files.is_empty() { return Ok(0); }
    let old: Vec<_> = api.list_attachments(number)?.into_iter()
        .filter(|a| a.name.ends_with(render::REPORT_ATTACHMENT_SUFFIX) || files.iter().any(|(n, _)| n == &a.name))
        .collect();
    for (name, data) in files { api.upload_attachment(number, name, data)?; }
    for a in old { api.delete_attachment(number, a.id)?; }
    Ok(files.len())
}

pub fn sync(api: &mut dyn IssueApi, r: &ScanResult, base_url: &str, repo: &str) -> Result<SyncReport> {
    Ok(publish(api, r, base_url, repo, true)?.report.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Kind;
    use crate::model::*;
    use crate::render::parse_state;

    #[derive(Default)]
    struct Fake { issues: Vec<Issue>, comments: Vec<(u64, String)>, calls: usize, labels: Vec<String>, listed: Vec<String>, next: u64, fail_edit: bool, fail_comment: bool,
        attachments: Vec<(u64, crate::gitea::Attachment)>, next_attachment: u64, fail_upload: bool }

    impl IssueApi for Fake {
        fn default_branch(&mut self) -> Result<String> { Ok("main".into()) }
        fn ensure_label(&mut self, n: &str) -> Result<()> { self.labels.push(n.into()); Ok(()) }
        fn list_issues(&mut self, l: &str) -> Result<Vec<Issue>> { self.listed.push(l.into()); Ok(self.issues.clone()) }
        fn create_issue(&mut self, t: &str, b: &str, l: &[String]) -> Result<u64> {
            self.calls += 1;
            self.next += 1;
            self.issues.push(Issue { number: self.next, title: t.into(), body: b.into(), open: true, labels: l.to_vec() });
            Ok(self.next)
        }
        fn edit_issue(&mut self, n: u64, t: &str, b: &str, open: bool) -> Result<()> {
            if self.fail_edit { anyhow::bail!("edit 실패"); }
            self.calls += 1;
            let i = self.issues.iter_mut().find(|i| i.number == n).unwrap();
            i.title = t.into(); i.body = b.into(); i.open = open;
            Ok(())
        }
        fn comment(&mut self, n: u64, b: &str) -> Result<()> { if self.fail_comment { anyhow::bail!("comment 실패"); } self.calls += 1; self.comments.push((n, b.into())); Ok(()) }
        fn list_attachments(&mut self, n: u64) -> Result<Vec<crate::gitea::Attachment>> {
            Ok(self.attachments.iter().filter(|(i, _)| *i == n).map(|(_, a)| a.clone()).collect())
        }
        fn delete_attachment(&mut self, n: u64, id: u64) -> Result<()> { self.attachments.retain(|(i, a)| !(*i == n && a.id == id)); Ok(()) }
        fn upload_attachment(&mut self, n: u64, name: &str, _data: &[u8]) -> Result<()> {
            if self.fail_upload { anyhow::bail!("upload 실패"); }
            self.next_attachment += 1;
            self.attachments.push((n, crate::gitea::Attachment { id: self.next_attachment, name: name.into() }));
            Ok(())
        }
    }

    fn f(rule: &str, file: &str, line: u32, sev: Severity) -> Finding {
        Finding { rule: rule.into(), file: file.into(), line, line_hash: format!("h{line}"), message: "m".into(), severity: sev, category: "c".into(), kind: Kind::Issue }
    }

    fn result(findings: Vec<Finding>) -> ScanResult {
        ScanResult {
            schema: SCHEMA, commit: "abc".into(), branch: Some("main".into()), findings, clones: vec![],
            metrics: Metrics::default(), coverage_status: CoverageStatus::default(), unanalyzed: vec![],
            publish: PublishConfig { max_new_issues: 20, labels: vec!["qualgate".into()], issues: IssueMode::Detail },
            active_dirs: vec![], active_rules: vec!["r".into()], gate_conditions: vec![],
            config_source: serde_json::Value::Null, new_hotspots: vec![], new_code_measured: false, coverage_required_missing: false,
            languages: Default::default(),
            matched: None, new_code: Default::default(),
        }
    }

    fn run(api: &mut Fake, r: &ScanResult) -> SyncReport { sync(api, r, "http://g", "o/r").unwrap() }

    fn by_key(api: &Fake, key: &str) -> Issue {
        api.issues.iter().find(|i| parse_state(&i.body).is_some_and(|s| s.key == key)).unwrap().clone()
    }

    const K: &str = "rule:r:a.java";

    fn summary_mode(findings: Vec<Finding>) -> ScanResult {
        let mut r = result(findings);
        r.publish.issues = IssueMode::Summary;
        r
    }

    #[test]
    fn summary_mode_keeps_only_the_summary_issue_with_rule_counts() {
        let mut a = Fake::default();
        let r = summary_mode(vec![f("r", "a.java", 1, Severity::High), f("r", "b.java", 2, Severity::High), f("q", "a.java", 3, Severity::Low)]);
        let out = publish(&mut a, &r, "http://g", "o/r", true).unwrap();
        assert_eq!(out.report.unwrap().created, 1);
        assert_eq!(a.issues.len(), 1);
        let summary = by_key(&a, SUMMARY_KEY);
        assert_eq!(out.summary_issue, Some(summary.number));
        assert!(summary.body.contains("**위반:** 3건 (핫스팟 0건) · 파일 2개 · 규칙 2개"), "{}", summary.body);
        assert!(summary.body.contains("| r | high | 2 | 2 |"), "{}", summary.body);
        assert!(summary.body.contains("첨부한 HTML 보고서"));
        // 같은 결과로 다시 돌면 아무것도 바꾸지 않는다.
        let calls = a.calls;
        assert_eq!(publish(&mut a, &r, "http://g", "o/r", true).unwrap().summary_issue, Some(summary.number));
        assert_eq!(a.calls, calls);
    }

    #[test]
    fn switching_to_summary_mode_closes_detail_issues_but_keeps_reviewed_hotspots() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High), f("r", "b.java", 1, Severity::High)]));
        let safe = by_key(&a, "rule:r:b.java").number;
        a.issues.iter_mut().find(|i| i.number == safe).unwrap().labels.push(SAFE_LABEL.into());
        let rep = run(&mut a, &summary_mode(vec![f("r", "a.java", 1, Severity::High), f("r", "b.java", 1, Severity::High)]));
        assert_eq!(rep.closed, 1);
        assert!(!by_key(&a, K).open);
        assert!(by_key(&a, "rule:r:b.java").open);
        assert!(a.comments.iter().any(|(n, c)| *n == by_key(&a, K).number && c == SUMMARY_MODE_CLOSE));
    }

    #[test]
    fn reports_replace_the_previous_ones_on_the_summary_issue() {
        let mut a = Fake::default();
        a.attachments.push((7, crate::gitea::Attachment { id: 100, name: "run1-java-analysis-report.html".into() }));
        a.attachments.push((7, crate::gitea::Attachment { id: 101, name: "screenshot.png".into() }));
        a.next_attachment = 200;
        let files = vec![("run2-java-analysis-report.html".to_string(), b"<html>".to_vec())];
        assert_eq!(attach_reports(&mut a, 7, &files).unwrap(), 1);
        let names: Vec<_> = a.attachments.iter().map(|(_, x)| x.name.as_str()).collect();
        assert_eq!(names, ["screenshot.png", "run2-java-analysis-report.html"]);
        assert_eq!(attach_reports(&mut a, 7, &[]).unwrap(), 0);
    }

    #[test]
    fn failed_upload_keeps_the_previous_report() {
        let mut a = Fake { fail_upload: true, ..Fake::default() };
        a.attachments.push((7, crate::gitea::Attachment { id: 1, name: "old-java-analysis-report.html".into() }));
        assert!(attach_reports(&mut a, 7, &[("new-java-analysis-report.html".to_string(), vec![])]).is_err());
        assert_eq!(a.attachments.len(), 1);
    }

    #[test]
    fn creates_issue_and_summary() {
        let mut a = Fake::default();
        let rep = run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        assert_eq!(rep.created, 2);
        assert!(by_key(&a, K).open);
        assert!(by_key(&a, SUMMARY_KEY).open);
        assert!(a.labels.contains(&IGNORED_LABEL.to_string()));
    }

    #[test]
    fn safe_hotspot_counts_as_reviewed_and_is_not_rewritten() {
        use crate::settings::{GateCondition, Metric, Op};
        let mut api = Fake::default();
        let mut r = result(vec![f("h", "a.py", 1, Severity::Low), f("h", "b.py", 2, Severity::Low)]);
        for finding in &mut r.findings { finding.kind = Kind::Hotspot; }
        r.new_hotspots = r.findings.clone();
        r.metrics.new_hotspots = Some(2);
        r.gate_conditions = vec![GateCondition { metric: Metric::NewHotspotsReviewed, op: Op::Lt, value: 100.0 }];
        let first = publish(&mut api, &r, "http://g", "o/r", true).unwrap();
        assert!(!first.gate.passed);
        let safe_no = api.issues.iter().find(|i| i.title.contains("a.py")).unwrap().number;
        let safe_before = api.issues.iter_mut().find(|i| i.number == safe_no).unwrap();
        safe_before.labels.push(SAFE_LABEL.into());
        let body_before = safe_before.body.clone();
        api.calls = 0;
        let outcome = publish(&mut api, &r, "http://g", "o/r", true).unwrap();
        assert!(!outcome.gate.passed);
        assert_eq!(outcome.gate.conditions[0].actual, Some(50.0));
        let safe_after = api.issues.iter().find(|i| i.number == safe_no).unwrap();
        assert_eq!(safe_after.body, body_before);
        assert!(safe_after.open);
        assert!(api.issues.iter().find(|i| parse_state(&i.body).is_some_and(|s| s.key == SUMMARY_KEY)).unwrap().body.contains("게이트:** 실패"));
        api.issues.iter_mut().find(|i| i.title.contains("b.py")).unwrap().labels.push(SAFE_LABEL.into());
        let outcome = publish(&mut api, &r, "http://g", "o/r", true).unwrap();
        assert!(outcome.gate.passed);
        assert_eq!(outcome.gate.conditions[0].actual, Some(100.0));
    }

    #[test]
    fn inactive_rule_issue_closes_as_ruleset_excluded() {
        let mut api = Fake::default();
        run(&mut api, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let mut r = result(vec![]);
        r.active_rules.clear();
        run(&mut api, &r);
        let issue = by_key(&api, K);
        assert!(!issue.open);
        assert!(api.comments.iter().any(|(_, c)| c.contains("룰셋에서 제외")));
    }

    #[test]
    fn sync_disabled_makes_no_api_calls_but_evaluates_gate() {
        use crate::settings::{GateCondition, Metric, Op};
        let mut api = Fake::default();
        let mut r = result(vec![]);
        r.metrics.new_issues = Some(1);
        r.gate_conditions = vec![GateCondition { metric: Metric::NewIssues, op: Op::Gt, value: 0.0 }];
        let outcome = publish(&mut api, &r, "http://g", "o/r", false).unwrap();
        assert!(!outcome.gate.passed);
        assert!(outcome.report.is_none());
        assert_eq!(api.calls, 0);
        assert!(api.listed.is_empty());
    }

    #[test]
    fn rerun_without_change_makes_no_calls() {
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        a.calls = 0;
        let rep = run(&mut a, &r);
        assert_eq!(a.calls, 0);
        assert_eq!(rep, SyncReport::default());
    }

    #[test]
    fn fixed_group_is_closed_with_comment() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let rep = run(&mut a, &result(vec![]));
        assert_eq!(rep.closed, 1);
        let i = by_key(&a, K);
        assert!(!i.open);
        assert!(a.comments.iter().any(|(n, _)| *n == i.number));
    }

    #[test]
    fn unanalyzed_file_keeps_issue_open() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let mut r = result(vec![]);
        r.unanalyzed = vec!["a.java".into()];
        let rep = run(&mut a, &r);
        assert_eq!(rep.closed, 0);
        assert!(by_key(&a, K).open);
    }

    #[test]
    fn recurrence_reopens_with_comment() {
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        run(&mut a, &result(vec![]));
        let rep = run(&mut a, &r);
        assert_eq!(rep.reopened, 1);
        assert!(by_key(&a, K).open);
    }

    #[test]
    fn ignored_label_is_left_alone() {
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        let n = by_key(&a, K).number;
        let i = a.issues.iter_mut().find(|i| i.number == n).unwrap();
        i.open = false;
        i.labels.push(IGNORED_LABEL.into());
        let rep = run(&mut a, &r);
        assert_eq!(rep.reopened, 0);
        assert!(!by_key(&a, K).open);
    }

    #[test]
    fn new_issue_cap_prefers_high_severity_and_reports_skipped() {
        let mut a = Fake::default();
        let mut r = result(vec![f("low", "a.java", 1, Severity::Low), f("crit", "a.java", 2, Severity::Critical)]);
        r.publish.max_new_issues = 1;
        let rep = run(&mut a, &r);
        assert_eq!(rep.skipped, 1);
        assert!(a.issues.iter().any(|i| parse_state(&i.body).is_some_and(|s| s.key == "rule:crit:a.java")));
        assert!(!a.issues.iter().any(|i| parse_state(&i.body).is_some_and(|s| s.key == "rule:low:a.java")));
        assert!(by_key(&a, SUMMARY_KEY).body.contains("1개"));
    }

    #[test]
    fn change_comment_counts_new_and_gone() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        run(&mut a, &result(vec![f("r", "a.java", 2, Severity::High), f("r", "a.java", 3, Severity::High)]));
        let i = by_key(&a, K);
        assert!(a.comments.iter().any(|(n, c)| *n == i.number && c.contains("신규 2건") && c.contains("해결 1건")));
    }

    #[test]
    fn human_issues_are_ignored() {
        let mut a = Fake::default();
        a.issues.push(Issue { number: 900, title: "x".into(), body: "사람이 쓴 이슈".into(), open: true, labels: vec!["qualgate".into()] });
        a.next = 900;
        run(&mut a, &result(vec![]));
        assert!(a.issues.iter().find(|i| i.number == 900).unwrap().open);
    }

    fn many(n: u32) -> Vec<Finding> { (0..n).map(|i| f("r", "a.java", i + 1, Severity::High)).collect() }

    #[test]
    fn surplus_part_is_closed_with_comment() {
        let mut a = Fake::default();
        let mut big = many(2000);
        for x in &mut big { x.message = "x".repeat(100); }
        run(&mut a, &result(big));
        let parts = a.issues.iter().filter(|i| parse_state(&i.body).is_some_and(|s| s.key == K)).count();
        assert!(parts > 1);
        let rep = run(&mut a, &result(many(1)));
        assert_eq!(rep.closed, parts - 1);
        let closed: Vec<&Issue> = a.issues.iter().filter(|i| !i.open).collect();
        assert_eq!(closed.len(), parts - 1);
        for i in closed { assert!(a.comments.iter().any(|(n, _)| *n == i.number)); }
    }

    #[test]
    fn blocked_surplus_part_stays_open() {
        let mut a = Fake::default();
        let mut big = many(2000);
        for x in &mut big { x.message = "x".repeat(100); }
        run(&mut a, &result(big));
        let mut r = result(many(1));
        r.unanalyzed = vec!["a.java".into()];
        let rep = run(&mut a, &r);
        assert_eq!(rep.closed, 0);
        assert!(a.issues.iter().all(|i| i.open));
    }

    #[test]
    fn ignored_summary_is_left_alone() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![]));
        let n = by_key(&a, SUMMARY_KEY).number;
        let before = by_key(&a, SUMMARY_KEY);
        let i = a.issues.iter_mut().find(|i| i.number == n).unwrap();
        i.labels.push(IGNORED_LABEL.into());
        a.calls = 0;
        let mut r = result(vec![]);
        r.commit = "other".into();
        let rep = run(&mut a, &r);
        assert_eq!(a.calls, 0);
        assert_eq!(rep.updated, 0);
        assert_eq!(by_key(&a, SUMMARY_KEY).body, before.body);
    }

    #[test]
    fn new_commit_with_same_findings_leaves_finding_issues_and_only_renews_the_summary() {
        // 위반별 이슈는 그대로 두고, 요약만 커밋마다 새로 만든다(이전 요약은 닫는다 - 만들기 1, 닫기 1 + 댓글 1).
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        let finding = by_key(&a, K);
        a.calls = 0;
        let mut next = r.clone();
        next.commit = "def".into();
        let rep = run(&mut a, &next);
        assert_eq!(a.calls, 3);
        assert_eq!(rep, SyncReport { created: 1, closed: 1, ..SyncReport::default() });
        assert_eq!(by_key(&a, K), finding);
    }

    #[test]
    fn summary_updates_when_metrics_change() {
        let mut a = Fake::default();
        let r = result(vec![]);
        run(&mut a, &r);
        a.calls = 0;
        let mut next = r.clone();
        next.metrics.coverage = Some(42.0);
        let rep = run(&mut a, &next);
        assert_eq!(rep.updated, 1);
        assert_eq!(a.calls, 1);
        assert!(by_key(&a, SUMMARY_KEY).body.contains("42.0"));
    }

    #[test]
    fn empty_config_labels_use_the_base_label() {
        let mut a = Fake::default();
        let mut r = result(vec![f("r", "a.java", 1, Severity::High)]);
        r.publish.labels.clear();
        run(&mut a, &r);
        assert_eq!(by_key(&a, K).labels, vec![BASE_LABEL.to_string()]);
        assert!(a.labels.contains(&BASE_LABEL.to_string()));
    }

    #[test]
    fn config_labels_are_additive_and_changing_them_keeps_issues() {
        let mut a = Fake::default();
        let mut r = result(vec![f("r", "a.java", 1, Severity::High)]);
        r.publish.labels = vec!["team-a".into(), BASE_LABEL.into()];
        run(&mut a, &r);
        assert_eq!(by_key(&a, K).labels, vec![BASE_LABEL.to_string(), "team-a".to_string()]);
        a.calls = 0;
        r.publish.labels = vec!["team-b".into()];
        assert_eq!(run(&mut a, &r), SyncReport::default());
        assert_eq!(a.calls, 0);
        assert_eq!(a.listed, vec![BASE_LABEL.to_string(); 2]);
    }

    #[test]
    fn human_text_below_state_does_not_orphan_the_issue() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let n = by_key(&a, K).number;
        a.issues.iter_mut().find(|i| i.number == n).unwrap().body.push_str("\n담당자 메모");
        // 항목이 그대로면 건드리지 않는다.
        let rep = run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        assert_eq!(rep, SyncReport::default());
        assert_eq!(a.issues.iter().filter(|i| i.title.contains("r: a.java")).count(), 1);
        // 고쳐지면 같은 이슈가 닫힌다.
        let rep = run(&mut a, &result(vec![]));
        assert_eq!(rep.closed, 1);
        assert!(!a.issues.iter().find(|i| i.number == n).unwrap().open);
    }

    #[test]
    fn human_issue_quoting_state_stays_untouched() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let state_body = by_key(&a, K).body;
        a.next = 900;
        a.issues.push(Issue { number: 900, title: "사람 이슈".into(), body: format!("> 인용\n{state_body}\n이어지는 글"), open: true, labels: vec![BASE_LABEL.into()] });
        run(&mut a, &result(vec![]));
        assert!(a.issues.iter().find(|i| i.number == 900).unwrap().open);
    }

    #[test]
    fn human_issue_quoting_state_at_the_end_stays_untouched() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        let state_line = by_key(&a, K).body.lines().rev().find(|l| l.starts_with("<!--")).unwrap().to_string();
        a.next = 900;
        a.issues.push(Issue { number: 900, title: "사람 이슈".into(), body: format!("> {state_line}"), open: true, labels: vec![BASE_LABEL.into()] });
        a.calls = 0;
        let rep = run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        assert_eq!(rep, SyncReport::default());
        assert_eq!(a.calls, 0);
        run(&mut a, &result(vec![]));
        let h = a.issues.iter().find(|i| i.number == 900).unwrap();
        assert!(h.open);
        assert_eq!(h.title, "사람 이슈");
    }

    #[test]
    fn old_render_version_is_rewritten_once() {
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        let n = by_key(&a, K).number;
        let i = a.issues.iter_mut().find(|i| i.number == n).unwrap();
        i.body = i.body.replace(&format!(",\"v\":{RENDER_VERSION}"), "");
        assert_eq!(parse_state(&i.body).unwrap().v, 0);
        a.calls = 0;
        let rep = run(&mut a, &r);
        assert_eq!(rep.updated, 1);
        assert_eq!(a.calls, 1);
        assert_eq!(parse_state(&by_key(&a, K).body).unwrap().v, RENDER_VERSION);
        a.calls = 0;
        assert_eq!(run(&mut a, &r), SyncReport::default());
        assert_eq!(a.calls, 0);
    }

    #[test]
    fn failed_close_edit_posts_no_comment() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        a.comments.clear();
        a.fail_edit = true;
        assert!(sync(&mut a, &result(vec![]), "http://g", "o/r").is_err());
        assert!(a.comments.is_empty());
        assert!(by_key(&a, K).open);
    }

    #[test]
    fn failed_close_comment_is_an_error_but_the_issue_is_closed() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![f("r", "a.java", 1, Severity::High)]));
        a.fail_comment = true;
        assert!(sync(&mut a, &result(vec![]), "http://g", "o/r").is_err());
        assert!(!by_key(&a, K).open);
        a.fail_comment = false;
        a.comments.clear();
        let rep = run(&mut a, &result(vec![]));
        assert_eq!(rep.closed, 0);
        assert!(a.comments.is_empty());
    }

    #[test]
    fn failed_reopen_edit_posts_no_comment() {
        let mut a = Fake::default();
        let r = result(vec![f("r", "a.java", 1, Severity::High)]);
        run(&mut a, &r);
        run(&mut a, &result(vec![]));
        a.comments.clear();
        a.fail_edit = true;
        assert!(sync(&mut a, &r, "http://g", "o/r").is_err());
        assert!(a.comments.is_empty());
    }

    #[test]
    fn each_commit_gets_its_own_summary_and_the_previous_one_is_closed() {
        let mut a = Fake::default();
        let first = publish(&mut a, &result(vec![]), "http://g", "o/r", true).unwrap().summary_issue.unwrap();
        let title = a.issues.iter().find(|i| i.number == first).unwrap().title.clone();
        assert!(title.ends_with(" [qualgate] [abc] 품질 요약") && render::is_bot_title(&title), "{title}");
        // 같은 커밋을 다시 돌리면 그 요약을 쓴다.
        assert_eq!(publish(&mut a, &result(vec![]), "http://g", "o/r", true).unwrap().summary_issue, Some(first));
        let mut next = result(vec![]);
        next.commit = "def4567890".into();
        let second = publish(&mut a, &next, "http://g", "o/r", true).unwrap().summary_issue.unwrap();
        assert_ne!(first, second);
        assert!(a.issues.iter().find(|i| i.number == second).unwrap().title.contains("[def4567]"));
        assert!(!a.issues.iter().find(|i| i.number == first).unwrap().open);
        assert!(a.comments.iter().any(|(n, c)| *n == first && c.contains(&format!("#{second}"))));
    }

    #[test]
    fn duplicate_summary_issues_are_closed_with_comment() {
        let mut a = Fake::default();
        run(&mut a, &result(vec![]));
        let first = by_key(&a, SUMMARY_KEY);
        a.next = 900;
        a.issues.push(Issue { number: 900, ..first.clone() });
        let rep = run(&mut a, &result(vec![]));
        assert_eq!(rep.closed, 1);
        assert!(a.issues.iter().find(|i| i.number == first.number).unwrap().open);
        assert!(!a.issues.iter().find(|i| i.number == 900).unwrap().open);
        assert!(a.comments.iter().any(|(n, _)| *n == 900));
        a.calls = 0;
        assert_eq!(run(&mut a, &result(vec![])), SyncReport::default());
        assert_eq!(a.calls, 0);
    }
}
