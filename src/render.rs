use crate::gatecalc::{ConditionStatus, GateResult};
use crate::model::*;
use crate::settings::{Metric, Op};
use crate::track::Item;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_STATE_BYTES: usize = 40_000;
pub const SUMMARY_KEY: &str = "summary";
const MARK: &str = "<!-- qualgate:v1 ";
const TITLE_PREFIX: &str = "[qualgate]";
const COMMIT_LINE: &str = "**커밋:**";

/// 렌더러가 바뀌어 본문 형식이 달라질 때 올린다. 저장된 값과 다르면 이슈 본문을 한 번 다시 쓴다.
pub const RENDER_VERSION: u32 = 2;

/// 핫스팟 이슈 본문의 검토 안내. 라벨 이름은 `sync::SAFE_LABEL`과 같다.
pub const HOTSPOT_GUIDE: &str = "이 항목은 보안 핫스팟입니다. 코드를 검토해 안전하다고 판단되면 이 이슈에 `qualgate:safe` 라벨을 붙이세요. 라벨이 붙은 이슈의 항목은 검토된 것으로 보고 게이트의 신규 핫스팟 검토율에 반영합니다. 라벨을 붙인 이슈는 다시 열거나 갱신하지 않고, 코드가 사라지면 닫습니다.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueState {
    pub key: String, pub part: usize, pub items: Vec<Item>,
    /// 렌더 버전. 없으면 0(이 필드 도입 전 이슈).
    #[serde(default)] pub v: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part { pub title: String, pub body: String, pub items: Vec<Item> }

#[derive(Debug, Clone, PartialEq)]
pub struct Desired { pub key: String, pub title: String, pub severity: Severity, pub parts: Vec<Part> }

fn state_comment(st: &IssueState) -> String {
    let json = serde_json::to_string(st).expect("상태 직렬화");
    // JSON 안의 `-->`가 HTML 주석을 닫지 않도록 이스케이프한다.
    // `<`도 이스케이프해 메시지 속 마커가 `rfind`를 속이지 못하게 한다.
    format!("{MARK}{} -->", json.replace("-->", "--\\u003e").replace('<', "\\u003c"))
}

fn parse_marker(body: &str, must_end_body: bool) -> Option<IssueState> {
    let start = body.rfind(MARK)? + MARK.len();
    let end = start + body[start..].find(" -->")?;
    if must_end_body && !body[end + " -->".len()..].trim().is_empty() { return None; }
    serde_json::from_str(&body[start..end]).ok()
}

/// 상태 주석은 본문 끝에 있어야 한다. 뒤에 글이 이어지면 인용된 것이므로 무시한다.
pub fn parse_state(body: &str) -> Option<IssueState> { parse_marker(body, true) }

/// 봇 이슈는 제목이 `[qualgate]`로 시작하고 상태 주석이 있는 것뿐이다. 제목이 다르면 사람이 만든 이슈
/// (상태 주석을 인용했을 수도 있다)이므로 관리하지 않는다. 봇 제목이면 사람이 주석 아래에 글을 덧붙여도
/// 추적을 잃지 않게 마지막 마커를 받아들인다.
pub fn parse_issue_state(title: &str, body: &str) -> Option<IssueState> {
    if !is_bot_title(title) { return None; }
    parse_marker(body, false)
}

/// 봇 제목: `[qualgate] …`(위반별 이슈, 옛 요약) 또는 `yy-mm-dd [qualgate] …`(요약 이슈).
pub fn is_bot_title(title: &str) -> bool {
    if title.starts_with(TITLE_PREFIX) { return true; }
    let b = title.as_bytes();
    b.len() > 8
        && b[..8].iter().enumerate().all(|(i, c)| if i == 2 || i == 5 { *c == b'-' } else { c.is_ascii_digit() })
        && title[8..].starts_with(&format!(" {TITLE_PREFIX}"))
}

/// 요약 이슈 제목의 커밋 칸 `[abc1234]`(커밋 앞 7자리). 같은 커밋의 요약을 이것으로 알아본다.
pub fn commit_tag(commit: &str) -> String { format!("[{}]", commit.get(..7).unwrap_or(commit)) }

/// 요약 이슈 제목의 날짜 `yy-mm-dd`. `offset_hours`는 UTC 와의 차(한국 9).
pub fn summary_date(t: std::time::SystemTime, offset_hours: i64) -> String {
    let shift = std::time::Duration::from_secs(offset_hours.unsigned_abs() * 3600);
    let local = if offset_hours >= 0 { t + shift } else { t.checked_sub(shift).unwrap_or(t) };
    crate::fetch::rfc3339(local)[2..10].to_string()
}

/// 커밋 줄을 빼고 같은지 본다. 커밋만 바뀐 요약은 갱신할 이유가 없다.
pub fn same_except_commit(a: &str, b: &str) -> bool {
    let rest = |s: &str| s.lines().filter(|l| !l.starts_with(COMMIT_LINE)).map(str::to_string).collect::<Vec<_>>();
    rest(a) == rest(b)
}

/// 저장소에서 온 글을 Markdown 문법 없이 그대로 보이게 한다.
/// Gitea는 백슬래시나 엔티티로 가린 `@`도 렌더링 후 멘션으로 처리하고, 표 안에서는 백슬래시
/// 이스케이프가 링크를 막지 못한다(실측, docs/verification.md). 그래서 엔티티를 쓰고 `@` 뒤에는
/// 폭 없는 공백을 넣는다.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '[' => out.push_str("&#91;"),
            ']' => out.push_str("&#93;"),
            '`' => out.push_str("&#96;"),
            '|' => out.push_str("&#124;"),
            '\\' => out.push_str("&#92;"),
            '_' => out.push_str("&#95;"),
            '*' => out.push_str("&#42;"),
            '@' => out.push_str("@\u{200b}"),
            '\n' | '\r' => out.push(' '),
            _ => out.push(c),
        }
    }
    out
}

fn cell(s: &str) -> String {
    let t: String = s.chars().take(200).collect();
    esc(&t)
}

/// 링크 경로를 퍼센트 인코딩한다. 공백, `#`, 한글 경로도 동작해야 한다.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn chunk_items(items: Vec<Item>) -> Vec<Vec<Item>> {
    let mut out = vec![];
    let mut cur = vec![];
    let mut size = 0;
    for it in items {
        let n = serde_json::to_string(&it).expect("항목 직렬화").len();
        if size + n > MAX_STATE_BYTES && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            size = 0;
        }
        size += n;
        cur.push(it);
    }
    if !cur.is_empty() || out.is_empty() { out.push(cur); }
    out
}

fn finish_parts(key: &str, title: &str, chunks: Vec<Vec<Item>>, table: impl Fn(&[Item]) -> String) -> Vec<Part> {
    let n = chunks.len();
    chunks.into_iter().enumerate().map(|(i, items)| {
        let t = if n > 1 { format!("{title} ({}/{n})", i + 1) } else { title.to_string() };
        let st = IssueState { key: key.to_string(), part: i, items: items.clone(), v: RENDER_VERSION };
        Part { title: t, body: format!("{}\n\n{}\n", table(&items), state_comment(&st)), items }
    }).collect()
}

/// 위반의 추적 항목.
pub fn item_of(f: &Finding) -> Item {
    Item { rule: f.rule.clone(), file: f.file.clone(), line: f.line, line_hash: f.line_hash.clone(), message: f.message.clone() }
}

/// 위반 그룹(규칙·파일)의 이슈 키.
pub fn rule_key(rule: &str, file: &str) -> String { format!("rule:{rule}:{file}") }

pub fn desired(r: &ScanResult, base_url: &str, repo: &str) -> Vec<Desired> {
    desired_filtered(r, base_url, repo, &mut |_, items| items)
}

/// `keep(키, 그룹의 모든 항목)`이 돌려준 항목만으로 이슈를 만든다. 남은 항목이 없으면 그 그룹은 빠진다.
pub fn desired_filtered(r: &ScanResult, base_url: &str, repo: &str, keep: &mut dyn FnMut(&str, Vec<Item>) -> Vec<Item>) -> Vec<Desired> {
    let link = |file: &str, line: u32| format!("{base_url}/{repo}/src/commit/{}/{}#L{line}", r.commit, encode_path(file));
    let mut out = vec![];
    let mut groups: BTreeMap<(String, String), Vec<&Finding>> = BTreeMap::new();
    for f in &r.findings { groups.entry((f.rule.clone(), f.file.clone())).or_default().push(f); }
    for ((rule, file), mut fs) in groups {
        fs.sort_by_key(|f| f.line);
        let key = rule_key(&rule, &file);
        let items = keep(&key, fs.iter().map(|f| item_of(f)).collect());
        if items.is_empty() { continue; }
        let hotspot = fs[0].kind == crate::catalog::Kind::Hotspot;
        let title = if hotspot {
            format!("[qualgate] 핫스팟 {rule}: {file} ({}건)", items.len())
        } else {
            format!("[qualgate] {rule}: {file} ({}건)", items.len())
        };
        let severity = fs.iter().map(|f| f.severity).max().unwrap_or(Severity::Info);
        let message = fs[0].message.clone();
        let category = fs[0].category.clone();
        let table = |items: &[Item]| {
            let mut b = if hotspot { format!("{HOTSPOT_GUIDE}\n\n") } else { String::new() };
            b.push_str(&format!("**규칙:** {}  \n**심각도:** {severity:?}  \n**분류:** {}\n\n{}\n\n| 위치 | 내용 |\n|---|---|\n", esc(&rule), esc(&category), cell(&message)));
            for it in items.iter().take(50) {
                b.push_str(&format!("| [{}:{}]({}) | {} |\n", esc(&it.file), it.line, link(&it.file, it.line), cell(&it.message)));
            }
            if items.len() > 50 { b.push_str(&format!("\n외 {}건\n", items.len() - 50)); }
            b
        };
        let parts = finish_parts(&key, &title, chunk_items(items), table);
        out.push(Desired { key, title, severity, parts });
    }
    for g in &r.clones {
        let key = format!("clone:{}", g.key);
        let files: std::collections::BTreeSet<&str> = g.parts.iter().map(|p| p.file.as_str()).collect();
        let first = files.iter().next().copied().unwrap_or("");
        let title = format!("[qualgate] 중복 코드: {first} 외 {}개 파일 ({}줄)", files.len().saturating_sub(1), g.lines);
        let items = keep(&key, g.parts.iter().map(|p| Item {
            rule: "duplication".into(), file: p.file.clone(), line: p.start_line,
            line_hash: g.key.clone(), message: format!("{}-{}", p.start_line, p.end_line),
        }).collect());
        if items.is_empty() { continue; }
        let table = |items: &[Item]| {
            let mut b = String::from("같은 코드가 여러 위치에 있습니다. 공통 코드로 추출하세요.\n\n| 위치 | 줄 |\n|---|---|\n");
            for it in items.iter().take(50) {
                b.push_str(&format!("| [{}:{}]({}) | {} |\n", esc(&it.file), it.line, link(&it.file, it.line), esc(&it.message)));
            }
            if items.len() > 50 { b.push_str(&format!("\n외 {}건\n", items.len() - 50)); }
            b
        };
        let parts = finish_parts(&key, &title, chunk_items(items), table);
        out.push(Desired { key, title, severity: Severity::Medium, parts });
    }
    out
}

fn pct(v: Option<f64>) -> String { v.map_or("측정 안 됨".to_string(), |x| format!("{x:.1}%")) }

fn is_count(m: Metric) -> bool { matches!(m, Metric::NewIssues | Metric::Issues) }

fn metric_value(m: Metric, v: f64) -> String { if is_count(m) { format!("{v:.0}건") } else { format!("{v:.1}%") } }

/// 설정 출처(`source.json` 내용과 룰셋 이름)의 문자열 값. 없으면 "알 수 없음".
fn source_field(r: &ScanResult, key: &str) -> String {
    r.config_source.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map_or("알 수 없음".to_string(), esc)
}

/// 첨부하는 보고서 파일 이름의 끝(`report::file_name`). 요약 이슈의 옛 보고서를 이것으로 알아본다.
pub const REPORT_ATTACHMENT_SUFFIX: &str = "-analysis-report.html";

/// 요약 모드의 위반 개요 - 규칙별 건수(심각도 높은 것부터 20개). 위치와 코드는 첨부 보고서에 있다.
fn findings_overview(r: &ScanResult) -> String {
    if r.findings.is_empty() { return "**위반:** 없음\n\n".to_string(); }
    let hotspots = r.findings.iter().filter(|f| f.kind == crate::catalog::Kind::Hotspot).count();
    let files: std::collections::BTreeSet<&str> = r.findings.iter().map(|f| f.file.as_str()).collect();
    let mut by_rule: BTreeMap<&str, (Severity, usize, std::collections::BTreeSet<&str>)> = BTreeMap::new();
    for f in &r.findings {
        let e = by_rule.entry(f.rule.as_str()).or_insert((f.severity, 0, Default::default()));
        e.0 = e.0.max(f.severity);
        e.1 += 1;
        e.2.insert(f.file.as_str());
    }
    let mut rows: Vec<_> = by_rule.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)).then(a.0.cmp(b.0)));
    let mut b = format!("**위반:** {}건 (핫스팟 {hotspots}건) · 파일 {}개 · 규칙 {}개  \n위치와 코드는 이 이슈에 첨부한 HTML 보고서(`*{REPORT_ATTACHMENT_SUFFIX}`)에 있습니다.\n\n",
        r.findings.len(), files.len(), rows.len());
    b.push_str("| 규칙 | 심각도 | 건수 | 파일 |\n|---|---|---|---|\n");
    for (rule, (sev, n, fs)) in rows.iter().take(20) {
        b.push_str(&format!("| {} | {} | {n} | {} |\n", cell(rule), format!("{sev:?}").to_lowercase(), fs.len()));
    }
    if rows.len() > 20 { b.push_str(&format!("\n외 규칙 {}개\n", rows.len() - 20)); }
    b.push('\n');
    b
}

/// 요약 이슈. 제목은 `yy-mm-dd [qualgate] [커밋7자리] 품질 요약`이다 - 빌드(커밋)마다 새 요약 이슈가 생긴다.
pub fn summary(r: &ScanResult, skipped: usize, gate: &GateResult, date: &str) -> (String, String) {
    let mut b = format!("**게이트:** {}  \n{COMMIT_LINE} `{}`\n\n", if gate.passed { "통과" } else { "실패" }, r.commit);
    b.push_str(&format!("**설정:** 저장소 {} (ref {}), 커밋 {}  \n**룰셋:** {}\n\n",
        source_field(r, "config_repo"), source_field(r, "ref"), source_field(r, "config_commit"), source_field(r, "ruleset")));
    if let Some(p) = &r.matched { b.push_str(&format!("**브랜치 규칙:** {}\n\n", esc(p))); }
    if gate.conditions.is_empty() {
        b.push_str("게이트 조건이 없어 항상 통과합니다.\n\n");
    } else {
        b.push_str("| 조건 | 실제 | 기준(실패) | 결과 |\n|---|---|---|---|\n");
        for c in &gate.conditions {
            let op = match c.op { Op::Gt => "초과", Op::Lt => "미만" };
            let status = match c.status { ConditionStatus::Passed => "통과", ConditionStatus::Failed => "실패", ConditionStatus::Skipped => "건너뜀" };
            b.push_str(&format!("| {} | {} | {} {} | {status} |\n", c.metric.as_str(),
                c.actual.map_or("측정 안 됨".to_string(), |v| metric_value(c.metric, v)), metric_value(c.metric, c.value), op));
        }
        b.push('\n');
    }
    b.push_str(&format!(
        "| 지표 | 값 |\n|---|---|\n| 전체 커버리지 | {} |\n| 신규 코드 커버리지 | {} |\n| 전체 중복률 | {} |\n| 신규 코드 중복률 | {} |\n\n",
        pct(r.metrics.coverage), pct(r.metrics.new_coverage), pct(r.metrics.duplicated_lines), pct(r.metrics.new_duplicated_lines)));
    let list = |title: &str, v: &[String], b: &mut String| {
        if v.is_empty() { return; }
        b.push_str(&format!("**{title} ({}개):** ", v.len()));
        b.push_str(&v.iter().take(20).map(|s| esc(s)).collect::<Vec<_>>().join(", "));
        if v.len() > 20 { b.push_str(&format!(" 외 {}개", v.len() - 20)); }
        b.push_str("\n\n");
    };
    if r.publish.issues == IssueMode::Summary { b.push_str(&findings_overview(r)); }
    list("분석 실패 파일", &r.unanalyzed, &mut b);
    list("커버리지 리포트 미포함", &r.coverage_status.not_in_report, &mut b);
    list("리포트 경로 매칭 실패", &r.coverage_status.unresolved, &mut b);
    if skipped > 0 { b.push_str(&format!("생성 제한으로 이번에 등록하지 못한 이슈: {skipped}개\n\n")); }
    let st = IssueState { key: SUMMARY_KEY.to_string(), part: 0, items: vec![], v: RENDER_VERSION };
    b.push_str(&state_comment(&st));
    b.push('\n');
    (format!("{date} {TITLE_PREFIX} {} 품질 요약", commit_tag(&r.commit)), b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Kind;

    fn f(rule: &str, file: &str, line: u32, msg: &str, sev: Severity) -> Finding {
        Finding { rule: rule.into(), file: file.into(), line, line_hash: "h".into(), message: msg.into(), severity: sev, category: "c".into(), kind: Kind::Issue }
    }

    fn result() -> ScanResult {
        ScanResult {
            schema: SCHEMA, commit: "abc".into(), branch: Some("main".into()),
            findings: vec![
                f("r1", "a.java", 3, "m --> x", Severity::Low),
                f("r1", "a.java", 1, "m", Severity::High),
                f("r2", "a.java", 2, "m", Severity::Medium),
            ],
            clones: vec![CloneGroup { key: "ck".into(), lines: 12, parts: vec![
                ClonePart { file: "a.kt".into(), start_line: 1, end_line: 12 },
                ClonePart { file: "b.kt".into(), start_line: 5, end_line: 16 },
            ]}],
            metrics: Metrics { coverage: Some(70.5), ..Default::default() },
            coverage_status: CoverageStatus::default(),
            unanalyzed: vec![],
            publish: PublishConfig { max_new_issues: 20, labels: vec!["qualgate".into()], issues: IssueMode::Detail },
            active_dirs: vec![], active_rules: vec![], gate_conditions: vec![],
            config_source: serde_json::Value::Null, new_hotspots: vec![], new_code_measured: false, coverage_required_missing: false,
            languages: Default::default(),
            matched: None, new_code: Default::default(),
        }
    }

    fn pass() -> GateResult { GateResult { passed: true, conditions: vec![] } }

    #[test]
    fn hotspot_group_has_hotspot_title_and_review_guide() {
        let mut r = result();
        r.findings = vec![f("h1", "a.py", 2, "m", Severity::Low), f("h1", "a.py", 5, "m", Severity::Low)];
        for x in &mut r.findings { x.kind = Kind::Hotspot; }
        r.clones.clear();
        let d = desired(&r, "http://g", "o/r");
        assert_eq!(d[0].key, "rule:h1:a.py");
        assert_eq!(d[0].parts[0].title, "[qualgate] 핫스팟 h1: a.py (2건)");
        assert!(d[0].parts[0].body.contains("`qualgate:safe` 라벨"), "{}", d[0].parts[0].body);
        // 일반 이슈 본문에는 안내가 없다.
        assert!(!desired(&result(), "http://g", "o/r")[0].parts[0].body.contains("qualgate:safe"));
    }

    #[test]
    fn filtered_items_drop_empty_groups_and_count_the_rest() {
        let d = desired_filtered(&result(), "http://g", "o/r", &mut |key, mut items| {
            if key == "rule:r1:a.java" { items.retain(|i| i.line == 1); items } else if key == "clone:ck" { vec![] } else { items }
        });
        let g = d.iter().find(|x| x.key == "rule:r1:a.java").unwrap();
        assert_eq!(g.parts[0].title, "[qualgate] r1: a.java (1건)");
        assert_eq!(g.parts[0].items.len(), 1);
        assert!(!d.iter().any(|x| x.key == "clone:ck"));
    }

    #[test]
    fn summary_shows_conditions_config_source_and_ruleset() {
        use crate::gatecalc::Condition;
        let mut r = result();
        r.config_source = serde_json::json!({"config_repo": "jenny/qualgate-config", "ref": "main", "config_commit": "c0ffee", "ruleset": "std"});
        let gate = GateResult { passed: false, conditions: vec![
            Condition { metric: Metric::NewIssues, op: Op::Gt, value: 0.0, actual: Some(3.0), status: ConditionStatus::Failed },
            Condition { metric: Metric::NewCoverage, op: Op::Lt, value: 80.0, actual: None, status: ConditionStatus::Skipped },
            Condition { metric: Metric::NewHotspotsReviewed, op: Op::Lt, value: 100.0, actual: Some(50.0), status: ConditionStatus::Failed },
        ]};
        let (_, b) = summary(&r, 0, &gate, "26-12-11");
        assert!(b.contains("**게이트:** 실패"), "{b}");
        assert!(b.contains("| new_issues | 3건 | 0건 초과 | 실패 |"), "{b}");
        assert!(b.contains("| new_coverage | 측정 안 됨 | 80.0% 미만 | 건너뜀 |"), "{b}");
        assert!(b.contains("| new_hotspots_reviewed | 50.0% | 100.0% 미만 | 실패 |"), "{b}");
        assert!(b.contains("jenny/qualgate-config") && b.contains("c0ffee") && b.contains("**룰셋:** std"), "{b}");
        let (_, empty) = summary(&result(), 0, &pass(), "26-12-11");
        assert!(empty.contains("**게이트:** 통과") && empty.contains("게이트 조건이 없어"), "{empty}");
        assert!(empty.contains("**룰셋:** 알 수 없음"), "{empty}");
    }

    #[test]
    fn groups_by_rule_and_file_with_highest_severity() {
        let d = desired(&result(), "http://g", "o/r");
        let g = d.iter().find(|x| x.key == "rule:r1:a.java").unwrap();
        assert_eq!(g.severity, Severity::High);
        assert_eq!(g.parts[0].items.len(), 2);
        assert_eq!(g.title, "[qualgate] r1: a.java (2건)");
        assert!(g.parts[0].body.contains("http://g/o/r/src/commit/abc/a.java#L1"));
        let c = d.iter().find(|x| x.key == "clone:ck").unwrap();
        assert_eq!(c.title, "[qualgate] 중복 코드: a.kt 외 1개 파일 (12줄)");
    }

    #[test]
    fn state_round_trips_even_with_comment_terminator() {
        let d = desired(&result(), "http://g", "o/r");
        let g = d.iter().find(|x| x.key == "rule:r1:a.java").unwrap();
        let st = parse_state(&g.parts[0].body).unwrap();
        assert_eq!(st.key, "rule:r1:a.java");
        assert_eq!(st.items, g.parts[0].items);
        assert!(st.items.iter().any(|i| i.message.contains("-->")));
    }

    #[test]
    fn human_issue_has_no_state() {
        assert_eq!(parse_state("그냥 이슈"), None);
        assert_eq!(parse_state("<!-- qualgate:v1 {broken -->"), None);
    }

    #[test]
    fn large_group_splits_into_parts() {
        let mut r = result();
        r.findings = (0..2000).map(|i| f("r", "a.java", i + 1, &"x".repeat(100), Severity::Low)).collect();
        r.clones.clear();
        let d = desired(&r, "http://g", "o/r");
        let g = &d[0];
        assert!(g.parts.len() > 1);
        assert!(g.parts[1].title.contains("(2/"));
        assert!(g.parts.iter().all(|p| p.body.len() < 60_000));
        assert_eq!(g.parts.iter().map(|p| p.items.len()).sum::<usize>(), 2000);
    }

    #[test]
    fn table_shows_at_most_fifty_rows() {
        let mut r = result();
        r.findings = (0..60).map(|i| f("r", "a.java", i + 1, "m", Severity::Low)).collect();
        r.clones.clear();
        let b = &desired(&r, "http://g", "o/r")[0].parts[0].body;
        assert!(b.contains("외 10건"));
    }

    #[test]
    fn summary_title_is_date_task_commit_and_title() {
        let mut r = result();
        r.commit = "a1b2c3d4e5f6".into();
        assert_eq!(summary(&r, 0, &pass(), "26-12-11").0, "26-12-11 [qualgate] [a1b2c3d] 품질 요약");
        // 2026-12-10T20:00:00Z 는 한국 시간으로 12-11 이다.
        let t = crate::fetch::parse_rfc3339("2026-12-10T20:00:00Z").unwrap();
        assert_eq!(summary_date(t, 9), "26-12-11");
        assert_eq!(summary_date(t, 0), "26-12-10");
        assert_eq!(summary_date(t, -5), "26-12-10");
    }

    #[test]
    fn dated_summary_titles_are_bot_titles_and_others_are_not() {
        assert!(is_bot_title("26-12-11 [qualgate] [a1b2c3d] 품질 요약"));
        assert!(is_bot_title("[qualgate] 품질 요약"));
        assert!(!is_bot_title("26-12-11 회의록 [qualgate]"));
        assert!(!is_bot_title("2026-12-11 [qualgate] x"));
        assert!(!is_bot_title("가나-다라-마 [qualgate] x"));
    }

    #[test]
    fn summary_marks_unmeasured_and_skipped() {
        let (t, b) = summary(&result(), 3, &pass(), "26-12-11");
        assert_eq!(t, "26-12-11 [qualgate] [abc] 품질 요약");
        assert!(b.contains("70.5"));
        assert!(b.contains("측정 안 됨"));
        assert!(b.contains("3개"));
        assert_eq!(parse_state(&b).unwrap().key, SUMMARY_KEY);
    }

    #[test]
    fn marker_inside_message_round_trips() {
        let mut r = result();
        r.findings = vec![f("r1", "a.java", 1, "x <!-- qualgate:v1 {\"key\":\"evil\"} --> y", Severity::Low)];
        r.clones.clear();
        let d = desired(&r, "http://g", "o/r");
        let st = parse_state(&d[0].parts[0].body).unwrap();
        assert_eq!(st.key, "rule:r1:a.java");
        assert_eq!(st.items, d[0].parts[0].items);
    }

    #[test]
    fn quoted_marker_followed_by_prose_is_not_state() {
        let st = IssueState { key: "rule:r:a.java".into(), part: 0, items: vec![], v: RENDER_VERSION };
        let quoted = format!("> {}\n\n이건 사람이 인용한 것입니다.", state_comment(&st));
        assert_eq!(parse_state(&quoted), None);
        assert!(parse_state(&format!("본문\n{}\n\n", state_comment(&st))).is_some());
    }

    #[test]
    fn text_below_state_is_accepted_only_with_qualgate_title() {
        let st = IssueState { key: "rule:r:a.java".into(), part: 0, items: vec![], v: RENDER_VERSION };
        let body = format!("표\n{}\n\n담당자가 덧붙인 글", state_comment(&st));
        assert_eq!(parse_issue_state("[qualgate] r: a.java (1건)", &body).unwrap().key, st.key);
        assert_eq!(parse_issue_state("사람이 만든 이슈", &body), None);
        assert_eq!(parse_issue_state("[qualgate] 사람 글", "마커 없음"), None);
        // 제목이 다르면 상태 주석이 본문 끝에 있어도 사람 이슈다(인용일 수 있다).
        assert_eq!(parse_issue_state("사람이 만든 이슈", &format!("> {}", state_comment(&st))), None);
        assert_eq!(parse_issue_state("[qualgate] r: a.java (1건)", &format!("표\n{}\n", state_comment(&st))).unwrap().key, st.key);
    }

    #[test]
    fn underscores_and_asterisks_are_escaped_in_text_not_urls() {
        let mut r = result();
        r.findings = vec![f("r_x", "pkg/__init__.py", 1, "__proto__ and *bold*", Severity::Low)];
        r.clones.clear();
        let body = &desired(&r, "http://g", "o/r")[0].parts[0].body;
        let shown = &body[..body.rfind(MARK).unwrap()];
        assert!(shown.contains("&#95;&#95;init&#95;&#95;.py:1]"), "{shown}");
        assert!(shown.contains("&#95;&#95;proto&#95;&#95; and &#42;bold&#42;"), "{shown}");
        assert!(shown.contains("(http://g/o/r/src/commit/abc/pkg/__init__.py#L1)"), "{shown}");
        assert_eq!(parse_state(body).unwrap().items[0].message, "__proto__ and *bold*");
    }

    #[test]
    fn missing_render_version_defaults_to_zero() {
        let body = format!("{MARK}{{\"key\":\"k\",\"part\":0,\"items\":[]}} -->");
        assert_eq!(parse_state(&body).unwrap().v, 0);
        let d = desired(&result(), "http://g", "o/r");
        assert_eq!(parse_state(&d[0].parts[0].body).unwrap().v, RENDER_VERSION);
    }

    #[test]
    fn repo_text_cannot_create_markup() {
        let msg = "hi @victim ![x](http://e/i.png) \\\\[y](http://e) <img src=x> `c` &#64;v a|b";
        let mut r = result();
        r.findings = vec![f("r@x", "@evil[1]`x`.java", 1, msg, Severity::Low)];
        r.clones.clear();
        r.unanalyzed = vec!["`@u`.py".into()];
        let body = &desired(&r, "http://g", "o/r")[0].parts[0].body;
        let shown = &body[..body.rfind(MARK).unwrap()];
        let (_, sum) = summary(&r, 0, &pass(), "26-12-11");
        let sum_shown = sum[..sum.rfind(MARK).unwrap()].replace("`abc`", "");
        for text in [shown, sum_shown.as_str()] {
            assert!(!text.contains('`'), "{text}");
            assert!(!text.chars().collect::<Vec<_>>().windows(2).any(|w| w[0] == '@' && w[1].is_alphanumeric()), "{text}");
        }
        assert!(!shown.contains("<img") && !shown.contains("![") && !shown.contains("\\"), "{shown}");
        assert!(!shown.contains("&#64;") && !shown.contains("a|b"), "{shown}");
        assert!(shown.contains("&#91;1&#93;"), "{shown}");
        // 상태에는 원문이 그대로 남는다.
        assert_eq!(parse_state(body).unwrap().items[0].message, msg);
    }

    #[test]
    fn links_are_percent_encoded() {
        let mut r = result();
        r.findings = vec![f("r", "my dir/a#b 한.java", 3, "m", Severity::Low)];
        r.clones.clear();
        let body = &desired(&r, "http://g", "o/r")[0].parts[0].body;
        assert!(body.contains("http://g/o/r/src/commit/abc/my%20dir/a%23b%20%ED%95%9C.java#L3"), "{body}");
    }

    #[test]
    fn commit_only_summary_difference_is_ignored() {
        let r = result();
        let (_, a) = summary(&r, 0, &pass(), "26-12-11");
        let mut other = result();
        other.commit = "def".into();
        let (_, b) = summary(&other, 0, &pass(), "26-12-11");
        assert_ne!(a, b);
        assert!(same_except_commit(&a, &b));
        other.metrics.coverage = Some(10.0);
        assert!(!same_except_commit(&a, &summary(&other, 0, &pass(), "26-12-11").1));
    }
}
