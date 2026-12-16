//! 설정 저장소(전역 설정, 룰셋, 프로젝트)의 형식과 검증.
mod branch;
mod global;
mod project;
mod ruleset;
mod validate;

pub use branch::{BranchRule, NewCodeMode};
pub use global::Global;
pub use project::Project;
pub use ruleset::{LanguageSel, RuleOverride, Ruleset};
pub use validate::{load_dir_all, resolve, ruleset_for};
pub(crate) use validate::{valid_repo, valid_ruleset_name};

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    NewIssues,
    NewHotspotsReviewed,
    NewCoverage,
    NewDuplicatedLines,
    Issues,
    Coverage,
    DuplicatedLines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op { Gt, Lt }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateCondition { pub metric: Metric, pub op: Op, pub value: f64 }

/// 기본 게이트. 전역 `default_gate`가 비어 있을 때 쓴다.
pub const DEFAULT_GATE: [(Metric, Op, f64); 4] = [
    (Metric::NewIssues, Op::Gt, 0.0),
    (Metric::NewHotspotsReviewed, Op::Lt, 100.0),
    (Metric::NewCoverage, Op::Lt, 80.0),
    (Metric::NewDuplicatedLines, Op::Gt, 3.0),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError { pub file: String, pub message: String }

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}: {}", self.file, self.message) }
}
impl std::error::Error for ConfigError {}

/// 저장소와 브랜치에 적용할 설정. `project`의 `ruleset`과 `gate`에는 맞은 브랜치 규칙이 이미 반영되어 있다.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub global: Global, pub ruleset: Ruleset, pub project: Project, pub registered: bool,
    /// 맞은 브랜치 규칙의 패턴.
    pub matched: Option<String>,
    pub new_code: NewCodeMode,
    pub new_code_base: Option<String>,
}

impl Metric {
    /// 설정 파일에 쓰는 이름.
    pub fn as_str(self) -> &'static str {
        match self {
            Metric::NewIssues => "new_issues",
            Metric::NewHotspotsReviewed => "new_hotspots_reviewed",
            Metric::NewCoverage => "new_coverage",
            Metric::NewDuplicatedLines => "new_duplicated_lines",
            Metric::Issues => "issues",
            Metric::Coverage => "coverage",
            Metric::DuplicatedLines => "duplicated_lines",
        }
    }
}
