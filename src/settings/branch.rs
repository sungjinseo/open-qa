//! 브랜치 규칙 `[[branch]]`: 브랜치 이름 패턴별로 룰셋, 게이트, 신규 코드 기준을 바꾼다.
use super::GateCondition;
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};

/// 신규 코드의 기준.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NewCodeMode {
    /// `new_code_days`일 전의 커밋.
    #[default]
    Days,
    /// 대상 브랜치와 갈라진 커밋.
    MergeBase,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BranchRule {
    pub pattern: String,
    #[serde(default)]
    pub ruleset: Option<String>,
    #[serde(default)]
    pub new_code: NewCodeMode,
    /// `merge-base`의 대상 브랜치. 없으면 저장소의 기본 브랜치.
    #[serde(default)]
    pub new_code_base: Option<String>,
    /// 원래 게이트를 통째로 바꾼다. 없으면 원래 게이트를 쓴다.
    #[serde(default)]
    pub gate: Option<Vec<GateCondition>>,
}

/// `*`는 `/`를 넘지 않고, 경로 한 칸을 차지하는 `**`는 넘는다.
pub(super) fn matcher(pattern: &str) -> Result<GlobMatcher, globset::Error> {
    Ok(GlobBuilder::new(pattern).literal_separator(true).build()?.compile_matcher())
}

/// 위에서부터 처음 맞는 규칙. 형식이 틀린 패턴은 맞지 않는 것으로 본다(검증이 오류를 낸다).
pub(super) fn matching<'a>(rules: &'a [BranchRule], branch: Option<&str>) -> Option<&'a BranchRule> {
    let branch = branch?;
    rules.iter().find(|r| matcher(&r.pattern).is_ok_and(|m| m.is_match(branch)))
}

/// git이 브랜치 이름으로 받는 글자만 있는지(`git check-ref-format`의 규칙 중 refspec에 영향을 주는 것).
pub(super) fn valid_branch_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 255
        && !n.starts_with(['-', '/', '.']) && !n.ends_with(['/', '.'])
        && !n.contains("..") && !n.contains("//") && !n.contains("@{")
        && !n.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str) -> BranchRule {
        BranchRule { pattern: pattern.into(), ruleset: None, new_code: NewCodeMode::Days, new_code_base: None, gate: None }
    }

    fn hit(patterns: &[&str], branch: &str) -> Option<String> {
        let rules: Vec<_> = patterns.iter().map(|p| rule(p)).collect();
        matching(&rules, Some(branch)).map(|r| r.pattern.clone())
    }

    #[test]
    fn star_stays_within_a_segment_and_first_match_wins() {
        assert_eq!(hit(&["release/*"], "release/1.2").as_deref(), Some("release/*"));
        assert_eq!(hit(&["release/*"], "release/1/2"), None);
        assert_eq!(hit(&["release/**"], "release/1/2").as_deref(), Some("release/**"));
        assert_eq!(hit(&["*"], "feature/a"), None);
        assert_eq!(hit(&["**"], "feature/a").as_deref(), Some("**"));
        assert_eq!(hit(&["main"], "Main"), None);
        assert_eq!(hit(&["feature/a", "feature/*"], "feature/a").as_deref(), Some("feature/a"));
        assert_eq!(hit(&["feature/*", "feature/a"], "feature/a").as_deref(), Some("feature/*"));
        assert_eq!(hit(&["["], "["), None);
        assert!(matching(&[rule("**")], None).is_none());
    }

    #[test]
    fn branch_names_that_could_change_a_refspec_are_rejected() {
        for ok in ["main", "release/1.2", "기능/가"] { assert!(valid_branch_name(ok), "{ok}"); }
        for bad in ["", " ", "a b", "-x", "/a", "a/", "a:b", "a*", "a..b", "^a", "a~1", "a\nb"] { assert!(!valid_branch_name(bad), "{bad:?}"); }
    }
}
