use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use qualgate::gitea::{Client, IssueApi};
use qualgate::model::{ScanResult, SCHEMA};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(version, about = "코드 품질을 스캔해 Gitea 이슈로 동기화합니다")]
struct Cli { #[command(subcommand)] cmd: Cmd }

#[derive(Subcommand)]
enum Cmd {
    /// 설정 저장소에서 대상 저장소에 쓸 설정을 받아 검증하고 --out에 씁니다. --commit이 있으면 신규 코드 범위(newcode.json)도 계산합니다.
    FetchConfig {
        #[arg(long)] repo: String,
        #[arg(long)] branch: String,
        /// 스캔할 커밋의 전체 sha. 얕은 클론의 신규 코드 계산에 씁니다.
        #[arg(long)] commit: Option<String>,
        #[arg(long)] config_repo: String,
        #[arg(long = "ref", default_value = "main")] git_ref: String,
        #[arg(long)] out: PathBuf,
        /// 대상 저장소 이력을 받을 디렉터리(기본: --out의 상위 디렉터리의 history).
        #[arg(long)] history_dir: Option<PathBuf>,
    },
    /// 설정 디렉터리(fetch-config 출력)의 설정으로 코드를 스캔해 result.json을 씁니다. 네트워크가 필요 없습니다.
    Scan {
        #[arg(long, default_value = "/src")] src: PathBuf,
        #[arg(long)] config: PathBuf,
        #[arg(long, default_value = "/out")] out: PathBuf,
    },
    /// result.json으로 언어별 분석 보고서(html, md, xlsx)를 씁니다. 네트워크가 필요 없습니다.
    Report {
        #[arg(long, default_value = "/out")] out: PathBuf,
        /// 위치별 코드 조각을 읽을 소스 디렉터리. 없으면 조각 없이 씁니다.
        #[arg(long)] src: Option<PathBuf>,
        /// 보고서 형식. 쉼표로 여러 개(html,md,xlsx). `[html, md, xlsx]`도 받습니다. 비우면 만들지 않습니다.
        #[arg(long = "format", value_delimiter = ',', default_value = "html,md,xlsx")] formats: Vec<String>,
        /// 보고서를 쓸 디렉터리(기본: <out>/report).
        #[arg(long)] report_dir: Option<PathBuf>,
        /// 파일 이름 앞부분. <name>-<언어>-analysis-report.<형식> (기본: 대상 저장소 이름).
        #[arg(long)] name: Option<String>,
    },
    /// result.json을 Gitea 이슈에 반영합니다. 코드를 읽지 않습니다.
    Publish {
        #[arg(long)] repo: String,
        #[arg(long, default_value = "/out")] out: PathBuf,
        #[arg(long)] gate_result: Option<PathBuf>,
        /// 판정 요약(JSON 한 줄)을 쓸 파일. 쓰지 못해도 경고만 하고 판정과 종료 코드는 바꾸지 않습니다.
        #[arg(long)] summary_result: Option<PathBuf>,
        /// 판정 요약의 최대 바이트 수. 넘으면 지표, 사유, 통과한 조건 순으로 빼고, 그래도 넘으면 빈 파일을 씁니다.
        #[arg(long, default_value_t = qualgate::summary::DEFAULT_MAX_BYTES)] summary_max_bytes: usize,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)] fail_on_gate: bool,
        /// 이 디렉터리의 `*-analysis-report.html`(report 출력)을 품질 요약 이슈에 첨부합니다. 전에 붙인 보고서는 바꿉니다.
        #[arg(long)] attach_dir: Option<PathBuf>,
    },
    /// 설정 저장소 전체(전역, 룰셋, 프로젝트)를 검증합니다. 오류가 있으면 종료 코드 2.
    ValidateConfig { #[arg(long)] config_dir: PathBuf },
    /// 설정 저장소 초기 파일(qualgate.toml, 기본 룰셋, README)을 만듭니다.
    InitConfig { #[arg(long)] out: PathBuf },
    /// 규칙 카탈로그를 JSON 배열로 출력합니다.
    Catalog { #[arg(long, required = true)] json: bool },
}

fn rules_root() -> PathBuf { PathBuf::from(std::env::var("QUALGATE_RULES").unwrap_or_else(|_| "/rules".into())) }

fn do_scan(src: &Path, config: &Path, out: &Path) -> Result<()> {
    let file = out.join("result.json");
    if file.exists() { std::fs::remove_file(&file).context("이전 결과 삭제 실패")?; }
    let og = std::env::var("QUALGATE_OPENGREP").unwrap_or_else(|_| "opengrep".into());
    let repo = qualgate::scan::source_repo(&qualgate::scan::read_source(config)?)?;
    let r = qualgate::scan::scan(src, config, &repo, &rules_root(), &og)?;
    std::fs::create_dir_all(out)?;
    std::fs::write(&file, serde_json::to_vec_pretty(&r)?).context("결과 파일 쓰기 실패")?;
    println!("위반 {}건, 중복 그룹 {}개, 실행 규칙 {}개", r.findings.len(), r.clones.len(), r.active_rules.len());
    Ok(())
}

/// 첨부할 HTML 보고서(이름순). 디렉터리가 없으면 빈 목록이다 - 보고서 실패가 게시를 막지 않는다.
fn report_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut files: Vec<(String, Vec<u8>)> = entries.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.ends_with(qualgate::render::REPORT_ATTACHMENT_SUFFIX) || !e.path().is_file() { return None; }
            std::fs::read(e.path()).ok().map(|data| (name, data))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn do_publish(r: &ScanResult, repo: &str, gate_result: Option<&Path>, summary_result: Option<&Path>, summary_max_bytes: usize, fail_on_gate: bool, attach_dir: Option<&Path>) -> Result<i32> {
    let base = std::env::var("GITEA_URL").context("GITEA_URL 환경 변수가 필요합니다")?;
    let auth = qualgate::httpcfg::resolve_auth(&base)?;
    let mut api = Client::new(&base, repo, auth, qualgate::httpcfg::agent()?);
    let default = api.default_branch()?;
    let sync_issues = r.branch.as_deref() == Some(default.as_str());
    if !sync_issues { println!("Branch {:?} is not the default branch {default}; issue sync skipped.", r.branch); }
    let outcome = qualgate::sync::publish(&mut api, r, base.trim_end_matches('/'), repo, sync_issues)?;
    if let Some(path) = gate_result {
        let value = if outcome.gate.passed { "passed" } else { "failed" };
        std::fs::write(path, value).context("gate result write failed")?;
    }
    if let Some(path) = summary_result {
        let text = qualgate::summary::to_json(r, repo, &outcome.gate, sync_issues, summary_max_bytes).unwrap_or_else(|| {
            eprintln!("경고: 판정 요약을 {summary_max_bytes}바이트로 줄이지 못해 비워 둡니다");
            String::new()
        });
        if let Err(e) = std::fs::write(path, text) {
            eprintln!("경고: 판정 요약을 {}에 쓰지 못했습니다: {e}", path.display());
        }
    }
    if let Some(rep) = outcome.report { println!("Issues: created {}, updated {}, closed {}, reopened {}, skipped {}", rep.created, rep.updated, rep.closed, rep.reopened, rep.skipped); }
    if let (Some(dir), Some(number)) = (attach_dir, outcome.summary_issue) {
        let files = report_files(dir);
        if files.is_empty() {
            println!("첨부할 보고서가 없습니다: {}", dir.display());
        } else {
            // 첨부 실패는 게이트 판정을 바꾸지 않는다 - 경고만 남긴다.
            match qualgate::sync::attach_reports(&mut api, number, &files) {
                Ok(n) => println!("요약 이슈 #{number}에 보고서 {n}개를 첨부했습니다"),
                Err(e) => eprintln!("경고: 요약 이슈 #{number}에 보고서를 첨부하지 못했습니다: {e:#}"),
            }
        }
    }
    if !outcome.gate.conditions.is_empty() && outcome.gate.conditions.iter().all(|c| c.status == qualgate::gatecalc::ConditionStatus::Skipped) { println!("Warning: all gate conditions were skipped because their metrics were not measured."); }
    Ok(if !outcome.gate.passed && fail_on_gate { 1 } else { 0 })
}

fn load_result(out: &Path) -> Result<ScanResult> {
    let t = std::fs::read_to_string(out.join("result.json")).context("result.json이 없습니다. scan이 성공했는지 확인하세요")?;
    let v: serde_json::Value = serde_json::from_str(&t).context("result.json 형식 오류")?;
    if v["schema"] != SCHEMA { anyhow::bail!("result.json 스키마 {}을(를) 지원하지 않습니다 (지원: {SCHEMA})", v["schema"]); }
    serde_json::from_value(v).context("result.json 형식 오류")
}

struct ReportArgs { out: PathBuf, src: Option<PathBuf>, formats: Vec<String>, report_dir: Option<PathBuf>, name: Option<String> }

fn do_report(a: ReportArgs) -> Result<()> {
    let formats = qualgate::report::parse_formats(&a.formats)?;
    if formats.is_empty() { println!("보고서 형식이 지정되지 않아 보고서를 만들지 않습니다"); return Ok(()); }
    let r = load_result(&a.out)?;
    let catalog = load_catalog()?;
    let root = rules_root();
    let name = a.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
        r.config_source.get("repo").and_then(|v| v.as_str()).and_then(|s| s.rsplit('/').next()).unwrap_or("qualgate").to_string()
    });
    let inp = qualgate::report::Input {
        result: &r, catalog: &catalog, rules_root: &root, src: a.src.as_deref(), name,
        date: qualgate::fetch::rfc3339(std::time::SystemTime::now())[..10].to_string(),
    };
    let dir = a.report_dir.unwrap_or_else(|| a.out.join("report"));
    let files = qualgate::report::write_all(&inp, &formats, &dir)?;
    if files.is_empty() { println!("보고서를 만들 언어가 없습니다(코드 파일과 위반이 없음)"); }
    for f in &files { println!("보고서: {}", f.display()); }
    Ok(())
}

fn load_catalog() -> Result<qualgate::catalog::Catalog> {
    qualgate::catalog::Catalog::load(&rules_root())
}

fn validate_config(dir: &Path) -> Result<i32> {
    let catalog = load_catalog()?;
    match qualgate::settings::load_dir_all(dir, &catalog) {
        Ok(()) => { println!("설정이 올바릅니다: {}", dir.display()); Ok(0) }
        Err(errs) => {
            for e in &errs { eprintln!("오류: {e}"); }
            eprintln!("설정 오류 {}건", errs.len());
            Ok(2)
        }
    }
}

struct FetchArgs { repo: String, branch: String, commit: Option<String>, config_repo: String, git_ref: String, out: PathBuf, history_dir: Option<PathBuf> }

/// `GitHistory`(credential 임시 파일을 가진 `GitEnv` 포함)는 이 함수가 끝날 때 drop된다.
/// 프로세스 종료(`std::process::exit`)는 그 뒤 `main`에서만 한다.
fn do_fetch(a: FetchArgs) -> Result<()> {
    use qualgate::fetch::{self, FetchRequest, GitHistory, GiteaConfig, HistorySource};
    let base = std::env::var("GITEA_URL").context("GITEA_URL 환경 변수가 필요합니다")?;
    let auth = qualgate::httpcfg::resolve_auth(&base)?;
    let catalog = load_catalog()?;
    let client = Client::new(&base, &a.config_repo, auth.clone(), qualgate::httpcfg::agent()?);
    let mut cfg = GiteaConfig::new(client, &a.config_repo, &a.git_ref);
    // newcode.json의 head는 `git rev-parse`(소문자) 출력과 비교된다.
    let commit = a.commit.map(|c| c.to_ascii_lowercase());
    let mut hist = match &commit {
        Some(c) => {
            let dir = a.history_dir.clone().unwrap_or_else(|| match a.out.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.join("history"),
                _ => PathBuf::from("history"),
            });
            // credential store 임시 파일은 이력 디렉터리의 상위(Tekton의 /work)에 둔다.
            let setup = || -> Result<GitHistory> {
                let work = match dir.parent() { Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(), _ => PathBuf::from(".") };
                std::fs::create_dir_all(&work).with_context(|| format!("{} 생성 실패", work.display()))?;
                let env = qualgate::httpcfg::git_env(&auth, &base, &work)?;
                Ok(GitHistory::new(qualgate::httpcfg::clone_url(&base, &a.repo)?, a.branch.clone(), c.clone(), dir.clone(), env))
            };
            match setup() {
                Ok(h) => Some(h),
                Err(e) => {
                    fetch::warn_stderr(format!("대상 저장소 이력을 받을 준비를 하지 못했습니다: {e:#}. 신규 코드는 측정하지 않습니다(scan이 git 이력으로 계산할 수 있으면 그 값을 씁니다)"));
                    None
                }
            }
        }
        None => None,
    };
    let req = FetchRequest {
        repo: a.repo, branch: a.branch, commit, config_repo: a.config_repo, git_ref: a.git_ref,
        now: std::time::SystemTime::now(),
    };
    fetch::fetch(&mut cfg, hist.as_mut().map(|h| h as &mut dyn HistorySource), &req, &catalog, &a.out)?;
    println!("설정을 {}에 썼습니다{}", a.out.display(),
        if a.out.join("newcode.json").exists() { " (newcode.json 포함)" } else { "" });
    Ok(())
}

fn run(cli: Cli) -> Result<i32> {
    match cli.cmd {
        Cmd::FetchConfig { repo, branch, commit, config_repo, git_ref, out, history_dir } => {
            do_fetch(FetchArgs { repo, branch, commit, config_repo, git_ref, out, history_dir })?;
            Ok(0)
        }
        Cmd::Scan { src, config, out } => { do_scan(&src, &config, &out)?; Ok(0) }
        Cmd::Report { out, src, formats, report_dir, name } => { do_report(ReportArgs { out, src, formats, report_dir, name })?; Ok(0) }
        Cmd::Publish { repo, out, gate_result, summary_result, summary_max_bytes, fail_on_gate, attach_dir } => { let r = load_result(&out)?; do_publish(&r, &repo, gate_result.as_deref(), summary_result.as_deref(), summary_max_bytes, fail_on_gate, attach_dir.as_deref()) }
        Cmd::ValidateConfig { config_dir } => validate_config(&config_dir),
        Cmd::InitConfig { out } => {
            qualgate::initcfg::init_config(&out)?;
            println!("설정 저장소 초기 파일을 만들었습니다: {}", out.display());
            Ok(0)
        }
        Cmd::Catalog { .. } => {
            println!("{}", serde_json::to_string_pretty(&load_catalog()?.to_json())?);
            Ok(0)
        }
    }
}

fn main() {
    match run(Cli::parse()) {
        Ok(code) => std::process::exit(code),
        Err(e) => { eprintln!("오류: {e:#}"); std::process::exit(2); }
    }
}
