//! Filtering rules for archive creation (`--exclude`, presets, `.gitignore`).
//!
//! Shared verbatim by the desktop app, CLI, and MCP server so exclude semantics
//! stay identical everywhere.

use crate::error::{Error, Result};
use std::path::Path;

/// Built-in exclude rule presets for common development and OS clutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExcludePreset {
    /// OS metadata & clutter (`.DS_Store`, `__MACOSX`, `Thumbs.db`, `desktop.ini`, `._*`).
    OsClutter,
    /// Frontend build & cache directories (`node_modules`, `dist`, `build`, ...).
    Frontend,
    /// Version control metadata (`.git`, `.svn`, `.hg`).
    Vcs,
    /// Generic build artifacts & caches (`target`, `__pycache__`, `*.pyc`, ...).
    BuildArtifacts,
    /// IDE configuration and swap files (`.idea`, `.vscode`, `*.swp`).
    Ide,
}

impl ExcludePreset {
    /// All presets in canonical display order.
    pub const ALL: &'static [Self] = &[
        Self::OsClutter,
        Self::Frontend,
        Self::Vcs,
        Self::BuildArtifacts,
        Self::Ide,
    ];

    /// Stable machine identifier used by CLI flags, MCP parameters, and docs.
    pub const fn id(self) -> &'static str {
        match self {
            Self::OsClutter => "os_clutter",
            Self::Frontend => "frontend",
            Self::Vcs => "vcs",
            Self::BuildArtifacts => "build_artifacts",
            Self::Ide => "ide",
        }
    }

    /// Pattern list for this preset.
    pub const fn patterns(self) -> &'static [&'static str] {
        match self {
            Self::OsClutter => &[".DS_Store", "__MACOSX", "Thumbs.db", "desktop.ini", "._*"],
            Self::Frontend => &[
                "node_modules",
                "dist",
                "build",
                ".next",
                ".nuxt",
                ".vite",
                ".turbo",
                ".cache",
                "coverage",
            ],
            Self::Vcs => &[".git", ".svn", ".hg"],
            Self::BuildArtifacts => &[
                "target",
                "__pycache__",
                "*.pyc",
                ".venv",
                "venv",
                ".gradle",
                "out",
                "bin",
                "obj",
            ],
            Self::Ide => &[".idea", ".vscode", "*.swp"],
        }
    }

    /// Parse a preset name (case-insensitive; accepts `-` or `_` separators).
    pub fn parse(name: &str) -> Option<Self> {
        let norm = name.trim().to_ascii_lowercase().replace('-', "_");
        match norm.as_str() {
            "os_clutter" | "os" | "clutter" => Some(Self::OsClutter),
            "frontend" | "web" | "node" => Some(Self::Frontend),
            "vcs" | "git" => Some(Self::Vcs),
            "build_artifacts" | "build" | "artifacts" => Some(Self::BuildArtifacts),
            "ide" | "editor" => Some(Self::Ide),
            _ => None,
        }
    }
}

/// Filter configuration applied when recursively collecting inputs for archiving.
///
/// Filtering applies to children discovered while scanning input directories;
/// top-level input paths passed explicitly by the caller are never silently dropped.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CreateFilter {
    /// Custom exclude patterns (and optional `!pattern` negations).
    ///
    /// Supports:
    /// - Bare names: `node_modules`, `dist`, `.git`, `.DS_Store`
    /// - Directory-only trailing slash: `build/`
    /// - Path patterns and `*` / `?` / `**` wildcards: `*.log`, `src/**/temp`
    /// - Negation: `!important.log`
    pub exclude: Vec<String>,
    /// Recursively load and apply `.gitignore` files per directory level.
    pub respect_gitignore: bool,
}

impl CreateFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.exclude.is_empty() && !self.respect_gitignore
    }

    pub fn with_gitignore(mut self, enabled: bool) -> Self {
        self.respect_gitignore = enabled;
        self
    }

    pub fn with_preset(mut self, preset: ExcludePreset) -> Self {
        self.extend_preset(preset);
        self
    }

    pub fn extend_preset(&mut self, preset: ExcludePreset) {
        self.exclude
            .extend(preset.patterns().iter().map(|s| (*s).to_string()));
    }

    pub fn extend_presets(&mut self, presets: impl IntoIterator<Item = ExcludePreset>) {
        for preset in presets {
            self.extend_preset(preset);
        }
    }

    pub fn extend_excludes(&mut self, patterns: impl IntoIterator<Item = String>) {
        self.exclude.extend(patterns);
    }
}

/// Parse a custom preset list (CLI `--exclude-preset` or MCP `exclude_presets`).
pub fn resolve_presets(names: &[String]) -> Result<Vec<ExcludePreset>> {
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let preset = ExcludePreset::parse(name).ok_or_else(|| {
            let valid = ExcludePreset::ALL
                .iter()
                .map(|p| p.id())
                .collect::<Vec<_>>()
                .join("|");
            Error::other(format!(
                "unknown exclude preset '{name}' (expected one of: {valid})"
            ))
        })?;
        out.push(preset);
    }
    Ok(out)
}

/// Decision for a directory encountered during recursive traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirAction {
    /// Directory is not excluded; descend normally.
    Enter,
    /// Directory is excluded, but a later `!pattern` negation could re-include
    /// descendants, so descend with inherited exclusion state without emitting
    /// an empty directory shell.
    DescendForNegation,
    /// Directory is excluded and no later negation rule can re-include children;
    /// prune the entire subtree without reading its contents.
    Prune,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    /// Directory path relative to the top-level scanned input root (`""` = root / global).
    base_dir: String,
    pattern: String,
    anchored: bool,
    dir_only: bool,
    negated: bool,
    case_insensitive: bool,
}

impl CompiledRule {
    fn parse(raw: &str, base_dir: &str, is_gitignore: bool) -> Option<Self> {
        let mut s = raw.trim_end_matches(['\r', '\n']);
        if is_gitignore {
            s = trim_unescaped_trailing_spaces(s);
            if s.is_empty() || s.starts_with('#') {
                return None;
            }
        } else {
            s = s.trim();
            if s.is_empty() || s.starts_with('#') {
                return None;
            }
        }

        let mut negated = false;
        if let Some(rest) = s.strip_prefix('!') {
            negated = true;
            s = rest;
        } else if let Some(rest) = s.strip_prefix("\\!").or_else(|| s.strip_prefix("\\#")) {
            // Unescape leading `!` or `#` literal character.
            let prefix = &s[1..2];
            return Self::finish_parse(&format!("{prefix}{rest}"), base_dir, negated, is_gitignore);
        }
        Self::finish_parse(s, base_dir, negated, is_gitignore)
    }

    fn finish_parse(
        raw_pat: &str,
        base_dir: &str,
        negated: bool,
        is_gitignore: bool,
    ) -> Option<Self> {
        let mut pat = if !is_gitignore && raw_pat.contains('\\') {
            raw_pat.replace('\\', "/")
        } else {
            raw_pat.to_string()
        };

        let dir_only = pat.ends_with('/');
        if dir_only {
            while pat.ends_with('/') {
                pat.pop();
            }
        }
        if pat.is_empty() {
            return None;
        }

        let mut anchored = false;
        if let Some(rest) = pat.strip_prefix('/') {
            anchored = true;
            pat = rest.to_string();
        } else if let Some(rest) = pat.strip_prefix("./") {
            anchored = true;
            pat = rest.to_string();
        }
        while pat.starts_with('/') {
            pat.remove(0);
        }
        if pat.is_empty() {
            return None;
        }
        if pat.contains('/') {
            anchored = true;
        }

        let case_insensitive = !is_gitignore
            && (pat.eq_ignore_ascii_case("thumbs.db") || pat.eq_ignore_ascii_case("desktop.ini"));

        Some(Self {
            base_dir: base_dir.to_string(),
            pattern: pat,
            anchored,
            dir_only,
            negated,
            case_insensitive,
        })
    }

    fn matches(&self, rel_path: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let local = if self.base_dir.is_empty() {
            rel_path
        } else {
            match rel_path.strip_prefix(&self.base_dir) {
                Some(rest) => match rest.strip_prefix('/') {
                    Some(sub) => sub,
                    None => return false,
                },
                None => return false,
            }
        };
        if local.is_empty() {
            return false;
        }
        if self.anchored {
            glob_match_path(&self.pattern, local, is_dir, self.case_insensitive)
        } else {
            let name = local.rsplit('/').next().unwrap_or(local);
            glob_match_segment(&self.pattern, name, self.case_insensitive)
        }
    }

    /// Conservatively check whether this anchored negation rule could match any
    /// strict descendant path inside `dir_rel`.
    ///
    /// Bare filename negations (e.g. `!important.log`, `!keep.txt`) return `false`
    /// because Git `.gitignore` semantics do not allow re-including files inside an
    /// excluded directory via an unanchored pattern.
    fn could_match_descendant_of(&self, dir_rel: &str) -> bool {
        if !self.negated || !self.anchored {
            return false;
        }
        let dir_local = if self.base_dir.is_empty() {
            dir_rel
        } else if dir_rel == self.base_dir {
            return true;
        } else {
            match dir_rel.strip_prefix(&self.base_dir) {
                Some(rest) => match rest.strip_prefix('/') {
                    Some(sub) => sub,
                    None => return false,
                },
                None => return false,
            }
        };
        if dir_local.is_empty() {
            return true;
        }
        let pat_segs: Vec<&str> = self.pattern.split('/').collect();
        let dir_segs: Vec<&str> = dir_local.split('/').collect();
        can_match_strict_descendant(&pat_segs, &dir_segs, self.case_insensitive)
    }
}

fn trim_unescaped_trailing_spaces(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b' ' {
        if end >= 2 && bytes[end - 2] == b'\\' {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

/// Match a single path segment against a pattern where `*` and `?` do not cross `/`.
fn glob_match_segment(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let char_eq = |a: char, b: char| {
        if case_insensitive {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    };

    if pattern.is_ascii() && text.is_ascii() {
        let p = pattern.as_bytes();
        let t = text.as_bytes();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star, mut resume) = (usize::MAX, 0usize);
        while ti < t.len() {
            let eq = pi < p.len()
                && (p[pi] == b'?'
                    || if case_insensitive {
                        p[pi].eq_ignore_ascii_case(&t[ti])
                    } else {
                        p[pi] == t[ti]
                    });
            if eq {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star = pi;
                resume = ti;
                pi += 1;
            } else if star != usize::MAX {
                pi = star + 1;
                resume += 1;
                ti = resume;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        return pi == p.len();
    }

    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut resume) = (usize::MAX, 0usize);
    while ti < text.len() {
        let tc = text[ti..].chars().next().unwrap();
        if pi < pattern.len() {
            let pc = pattern[pi..].chars().next().unwrap();
            if pc == '?' || char_eq(pc, tc) {
                pi += pc.len_utf8();
                ti += tc.len_utf8();
                continue;
            }
            if pc == '*' {
                star = pi;
                resume = ti;
                pi += 1;
                continue;
            }
        }
        if star != usize::MAX {
            pi = star + 1;
            let rc = text[resume..].chars().next().unwrap();
            resume += rc.len_utf8();
            ti = resume;
        } else {
            return false;
        }
    }
    while pattern[pi..].starts_with('*') {
        pi += 1;
    }
    pi == pattern.len()
}

/// Match a slash-separated relative path against a gitignore/glob pattern supporting
/// `*` (single segment), `?` (single non-`/` char), and `**` (zero or more segments).
///
/// Trailing `/**` patterns (e.g. `dist/**`, `a/b/**`) match the directory itself
/// and all descendants, but never a regular file with the same name as the prefix.
fn glob_match_path(pattern: &str, path: &str, is_dir: bool, case_insensitive: bool) -> bool {
    let mut pat_segs: Vec<&str> = pattern.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    if !is_dir && pat_segs.len() > 1 && pat_segs.last() == Some(&"**") {
        // Require at least one segment under the prefix for non-directory entries.
        pat_segs.push("*");
    }
    match_segments(&pat_segs, &path_segs, case_insensitive)
}

fn match_segments(pat: &[&str], path: &[&str], case_insensitive: bool) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (usize::MAX, 0usize);

    while ti < path.len() {
        if pi < pat.len() && pat[pi] == "**" {
            // `**` matches zero or more path segments.
            star_p = pi;
            star_t = ti;
            pi += 1;
        } else if pi < pat.len() && glob_match_segment(pat[pi], path[ti], case_insensitive) {
            pi += 1;
            ti += 1;
        } else if star_p != usize::MAX {
            pi = star_p + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == "**" {
        pi += 1;
    }
    pi == pat.len()
}

/// Return `true` if `pat` could match any path strictly deeper than `dir_segs`.
fn can_match_strict_descendant(pat: &[&str], dir_segs: &[&str], case_insensitive: bool) -> bool {
    let mut reachable = vec![false; pat.len() + 1];
    reachable[0] = true;
    for i in 0..pat.len() {
        if reachable[i] && pat[i] == "**" {
            reachable[i + 1] = true;
        }
    }

    for seg in dir_segs {
        let mut next = vec![false; pat.len() + 1];
        for i in 0..pat.len() {
            if !reachable[i] {
                continue;
            }
            if pat[i] == "**" {
                next[i] = true;
                next[i + 1] = true;
            } else if glob_match_segment(pat[i], seg, case_insensitive) {
                next[i + 1] = true;
            }
        }
        for i in 0..pat.len() {
            if next[i] && pat[i] == "**" {
                next[i + 1] = true;
            }
        }
        if !next.iter().any(|&v| v) {
            return false;
        }
        reachable = next;
    }

    // Strict descendant requires at least one unconsumed pattern segment.
    reachable[..pat.len()].iter().any(|&v| v)
}

/// Evaluate a rule list in order against `(rel_path, is_dir)` starting from
/// `inherited` state. Returns `(excluded, last_match_index)`.
fn eval_rules(
    rules: &[CompiledRule],
    rel_path: &str,
    is_dir: bool,
    inherited: bool,
) -> (bool, Option<usize>) {
    let mut excluded = inherited;
    let mut last_match = None;
    for (idx, rule) in rules.iter().enumerate() {
        if rule.matches(rel_path, is_dir) {
            excluded = !rule.negated;
            last_match = Some(idx);
        }
    }
    (excluded, last_match)
}

/// Check whether any later anchored negation rule could match inside `dir_rel`.
fn has_later_negation_for_dir(
    rules: &[CompiledRule],
    after_idx: Option<usize>,
    dir_rel: &str,
) -> bool {
    let start = after_idx.map_or(0, |i| i + 1);
    rules[start..]
        .iter()
        .any(|r| r.could_match_descendant_of(dir_rel))
}

/// Per-walk matcher holding global custom rules and a stack of `.gitignore` rules.
pub(crate) struct FilterState {
    custom_rules: Vec<CompiledRule>,
    gitignore_rules: Vec<CompiledRule>,
    respect_gitignore: bool,
}

impl FilterState {
    pub(crate) fn new(filter: &CreateFilter) -> Self {
        let custom_rules = filter
            .exclude
            .iter()
            .filter_map(|raw| CompiledRule::parse(raw, "", false))
            .collect();
        Self {
            custom_rules,
            gitignore_rules: Vec::new(),
            respect_gitignore: filter.respect_gitignore,
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.respect_gitignore || !self.custom_rules.is_empty()
    }

    /// Push rules from `<dir>/.gitignore` (if `respect_gitignore` is enabled).
    /// Returns the number of rules pushed so the caller can pop them on exit.
    pub(crate) fn push_dir_gitignore(&mut self, dir: &Path, base_rel: &str) -> usize {
        if !self.respect_gitignore {
            return 0;
        }
        let gi_path = dir.join(".gitignore");
        let Ok(content) = std::fs::read_to_string(&gi_path) else {
            return 0;
        };
        let before = self.gitignore_rules.len();
        for line in content.lines() {
            if let Some(rule) = CompiledRule::parse(line, base_rel, true) {
                self.gitignore_rules.push(rule);
            }
        }
        self.gitignore_rules.len() - before
    }

    pub(crate) fn pop_rules(&mut self, count: usize) {
        let new_len = self.gitignore_rules.len().saturating_sub(count);
        self.gitignore_rules.truncate(new_len);
    }

    /// Decide whether a non-directory entry (file or symlink) should be excluded.
    ///
    /// Returns `true` if excluded.
    pub(crate) fn is_file_excluded(
        &self,
        rel_path: &str,
        parent_custom_excluded: bool,
        parent_gi_excluded: bool,
    ) -> bool {
        let (custom_ex, _) =
            eval_rules(&self.custom_rules, rel_path, false, parent_custom_excluded);
        if custom_ex {
            return true;
        }
        if self.respect_gitignore {
            let (gi_ex, _) = eval_rules(&self.gitignore_rules, rel_path, false, parent_gi_excluded);
            if gi_ex {
                return true;
            }
        }
        false
    }

    /// Decide whether to enter, conditionally descend, or prune a directory.
    ///
    /// Returns `(action, child_custom_excluded, child_gi_excluded)`.
    pub(crate) fn classify_dir(
        &self,
        rel_path: &str,
        parent_custom_excluded: bool,
        parent_gi_excluded: bool,
    ) -> (DirAction, bool, bool) {
        let (custom_ex, custom_idx) =
            eval_rules(&self.custom_rules, rel_path, true, parent_custom_excluded);
        if custom_ex && !has_later_negation_for_dir(&self.custom_rules, custom_idx, rel_path) {
            return (DirAction::Prune, true, parent_gi_excluded);
        }

        let (gi_ex, gi_idx) = if self.respect_gitignore {
            eval_rules(&self.gitignore_rules, rel_path, true, parent_gi_excluded)
        } else {
            (false, None)
        };
        if gi_ex && !has_later_negation_for_dir(&self.gitignore_rules, gi_idx, rel_path) {
            return (DirAction::Prune, custom_ex, true);
        }

        if custom_ex || gi_ex {
            (DirAction::DescendForNegation, custom_ex, gi_ex)
        } else {
            (DirAction::Enter, false, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_parsing_and_patterns() {
        assert_eq!(
            ExcludePreset::parse("os_clutter"),
            Some(ExcludePreset::OsClutter)
        );
        assert_eq!(
            ExcludePreset::parse("os-clutter"),
            Some(ExcludePreset::OsClutter)
        );
        assert_eq!(
            ExcludePreset::parse("FRONTEND"),
            Some(ExcludePreset::Frontend)
        );
        assert_eq!(ExcludePreset::parse("vcs"), Some(ExcludePreset::Vcs));
        assert_eq!(
            ExcludePreset::parse("build_artifacts"),
            Some(ExcludePreset::BuildArtifacts)
        );
        assert_eq!(
            ExcludePreset::parse("build-artifacts"),
            Some(ExcludePreset::BuildArtifacts)
        );
        assert_eq!(ExcludePreset::parse("ide"), Some(ExcludePreset::Ide));
        assert_eq!(ExcludePreset::parse("unknown"), None);

        assert!(ExcludePreset::OsClutter.patterns().contains(&".DS_Store"));
        assert!(ExcludePreset::OsClutter.patterns().contains(&"__MACOSX"));
        assert!(ExcludePreset::Frontend.patterns().contains(&"node_modules"));
        assert!(ExcludePreset::Frontend.patterns().contains(&"dist"));
        assert!(ExcludePreset::Vcs.patterns().contains(&".git"));
        assert!(ExcludePreset::BuildArtifacts.patterns().contains(&"target"));
        assert!(ExcludePreset::Ide.patterns().contains(&".vscode"));
    }

    #[test]
    fn custom_wildcards_and_dir_rules() {
        let filter = CreateFilter {
            exclude: vec!["*.log".into(), "build/".into(), "a/**/tmp".into()],
            respect_gitignore: false,
        };
        let state = FilterState::new(&filter);
        assert!(state.is_file_excluded("app.log", false, false));
        assert!(state.is_file_excluded("sub/dir/debug.log", false, false));
        assert!(!state.is_file_excluded("src/main.rs", false, false));

        // `build/` only matches directories, not files named `build`.
        assert_eq!(
            state.classify_dir("build", false, false).0,
            DirAction::Prune
        );
        assert_eq!(
            state.classify_dir("pkg/build", false, false).0,
            DirAction::Prune
        );
        assert!(!state.is_file_excluded("build", false, false));
        assert!(!state.is_file_excluded("pkg/build", false, false));

        // `a/**/tmp` matches zero or more intermediate segments.
        assert!(state.is_file_excluded("a/tmp", false, false));
        assert!(state.is_file_excluded("a/b/tmp", false, false));
        assert!(state.is_file_excluded("a/b/c/tmp", false, false));
        assert_eq!(
            state.classify_dir("a/b/tmp", false, false).0,
            DirAction::Prune
        );
        assert!(!state.is_file_excluded("x/a/b/tmp", false, false));
    }

    #[test]
    fn negation_prevents_premature_prune() {
        let filter = CreateFilter {
            exclude: vec!["logs/".into(), "!logs/important.log".into()],
            respect_gitignore: false,
        };
        let state = FilterState::new(&filter);
        let (action, cx, gx) = state.classify_dir("logs", false, false);
        assert_eq!(action, DirAction::DescendForNegation);
        assert!(cx);
        assert!(state.is_file_excluded("logs/debug.log", cx, gx));
        assert!(!state.is_file_excluded("logs/important.log", cx, gx));
    }

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn list_paths(archive: &Path) -> Vec<String> {
        let info = crate::list(archive, &crate::ListOptions::default()).unwrap();
        let mut names: Vec<String> = info
            .entries
            .into_iter()
            .map(|e| e.path.trim_end_matches('/').to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn presets_exclude_and_prune_directories() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        write_file(&proj.join("src/main.rs"), b"fn main() {}");
        write_file(
            &proj.join("node_modules/pkg/index.js"),
            b"module.exports={}",
        );
        write_file(&proj.join("dist/bundle.js"), b"console.log(1)");
        write_file(&proj.join(".git/HEAD"), b"ref: refs/heads/main");
        write_file(&proj.join(".DS_Store"), b"junk");
        write_file(&proj.join("sub/._apple"), b"junk");
        write_file(&proj.join("target/debug/app"), b"bin");
        write_file(&proj.join(".vscode/settings.json"), b"{}");

        let mut filter = CreateFilter::new();
        filter.extend_presets([
            ExcludePreset::OsClutter,
            ExcludePreset::Frontend,
            ExcludePreset::Vcs,
            ExcludePreset::BuildArtifacts,
            ExcludePreset::Ide,
        ]);

        // Prove `node_modules` directory is pruned without calling `read_dir` on it
        // (when running as a non-root Unix user).
        #[cfg(unix)]
        let _restore_perm = {
            use std::os::unix::fs::PermissionsExt;
            let nm = proj.join("node_modules");
            let orig = std::fs::metadata(&nm).unwrap().permissions();
            let mut locked = orig.clone();
            locked.set_mode(0o000);
            std::fs::set_permissions(&nm, locked).unwrap();
            struct Restore(std::path::PathBuf, std::fs::Permissions);
            impl Drop for Restore {
                fn drop(&mut self) {
                    let _ = std::fs::set_permissions(&self.0, self.1.clone());
                }
            }
            Restore(nm, orig)
        };

        let items = crate::formats::collect_inputs_filtered(&[proj], &filter).unwrap();
        let rels: Vec<&str> = items.iter().map(|i| i.rel.as_str()).collect();
        assert_eq!(rels, vec!["proj/src/main.rs"]);
    }

    #[test]
    fn custom_wildcards_dir_only_and_double_star_in_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        write_file(&root.join("keep.txt"), b"ok");
        write_file(&root.join("debug.log"), b"log");
        write_file(&root.join("src/nested.log"), b"log");
        // Directory named `build` should be excluded by `build/`,
        // while a regular file named `build` must be kept.
        write_file(&root.join("build/out.js"), b"out");
        write_file(&root.join("tools/build"), b"script");
        // `a/**/tmp` matches zero or more nested directories under `a`.
        write_file(&root.join("a/tmp/x.txt"), b"x");
        write_file(&root.join("a/b/c/tmp"), b"y");
        write_file(&root.join("a/keep.rs"), b"keep");
        write_file(&root.join("other/a/b/tmp"), b"keep");

        let filter = CreateFilter {
            exclude: vec!["*.log".into(), "build/".into(), "a/**/tmp".into()],
            respect_gitignore: false,
        };
        let items = crate::formats::collect_inputs_filtered(&[root], &filter).unwrap();
        let mut rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        rels.sort();
        assert_eq!(
            rels,
            vec![
                "repo/a/keep.rs",
                "repo/keep.txt",
                "repo/other/a/b/tmp",
                "repo/tools/build",
            ]
        );
    }

    #[test]
    fn multi_level_gitignore_with_comments_anchors_dirs_and_negation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        write_file(
            &root.join(".gitignore"),
            b"# comment line\n\n/root_only.txt\n*.log\n!important.log\nignored_dir/\n",
        );
        write_file(&root.join("root_only.txt"), b"skip");
        write_file(&root.join("sub/root_only.txt"), b"keep");
        write_file(&root.join("app.log"), b"skip");
        write_file(&root.join("important.log"), b"keep");
        write_file(&root.join("ignored_dir/secret.txt"), b"skip");
        write_file(&root.join("keep.rs"), b"keep");

        // Nested `.gitignore` overrides parent `*.log` rule for `special.log`.
        write_file(&root.join("sub/.gitignore"), b"!special.log\ntmp_sub/\n");
        write_file(&root.join("sub/debug.log"), b"skip");
        write_file(&root.join("sub/special.log"), b"keep");
        write_file(&root.join("sub/tmp_sub/x.txt"), b"skip");
        write_file(&root.join("sub/code.rs"), b"keep");

        let filter = CreateFilter::new().with_gitignore(true);
        let items = crate::formats::collect_inputs_filtered(&[root], &filter).unwrap();
        let mut rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        rels.sort();
        assert_eq!(
            rels,
            vec![
                "proj/.gitignore",
                "proj/important.log",
                "proj/keep.rs",
                "proj/sub/.gitignore",
                "proj/sub/code.rs",
                "proj/sub/root_only.txt",
                "proj/sub/special.log",
            ]
        );
    }

    #[test]
    fn top_level_explicit_dist_is_not_silently_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        write_file(&dist.join("bundle.js"), b"ok");
        write_file(&dist.join("nested/dist/inner.js"), b"excluded");

        let filter = CreateFilter::new().with_preset(ExcludePreset::Frontend);
        let items = crate::formats::collect_inputs_filtered(&[dist], &filter).unwrap();
        let rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        assert_eq!(rels, vec!["dist/bundle.js"]);
    }

    #[test]
    fn non_empty_filtered_dir_emits_no_empty_shell_and_all_excluded_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("site");
        write_file(&root.join("keep.txt"), b"ok");
        write_file(&root.join("only_logs/a.log"), b"skip");
        write_file(&root.join("only_logs/b.log"), b"skip");

        let filter = CreateFilter {
            exclude: vec!["*.log".into()],
            respect_gitignore: false,
        };
        let items =
            crate::formats::collect_inputs_filtered(std::slice::from_ref(&root), &filter).unwrap();
        let rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        assert_eq!(rels, vec!["site/keep.txt"]);

        // Now exclude everything -> clear Error::other
        let all_dir = dir.path().join("all_excluded");
        write_file(&all_dir.join("a.log"), b"1");
        write_file(&all_dir.join("b.log"), b"2");
        let err = crate::formats::collect_inputs_filtered(&[all_dir], &filter).err();
        assert!(
            matches!(err, Some(Error::Other(_))),
            "expected Error::Other when all inputs filtered out, got {err:?}"
        );
    }

    #[test]
    fn filter_applies_across_zip_7z_and_tar_gz() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("app");
        write_file(&proj.join("src/lib.rs"), b"pub fn ok() {}");
        write_file(&proj.join("node_modules/x/index.js"), b"skip");
        write_file(&proj.join("app.log"), b"skip");
        write_file(&proj.join(".git/config"), b"skip");

        let mut filter = CreateFilter::new()
            .with_preset(ExcludePreset::Frontend)
            .with_preset(ExcludePreset::Vcs);
        filter.extend_excludes(vec!["*.log".into()]);

        for (ext, fmt) in [
            ("zip", crate::Format::Zip),
            ("7z", crate::Format::SevenZ),
            ("tar.gz", crate::Format::TarGz),
        ] {
            let out = dir.path().join(format!("out.{ext}"));
            let opts = crate::CreateOptions {
                format: fmt,
                level: crate::Level::Store,
                password: None,
                split_size: None,
                filter: filter.clone(),
            };
            crate::create(&out, std::slice::from_ref(&proj), &opts, None).unwrap();
            let names = list_paths(&out);
            assert_eq!(names, vec!["app/src/lib.rs"], "format={ext}");
        }
    }

    #[test]
    fn add_filters_new_inputs_without_dropping_existing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let existing_file = dir.path().join("old.log");
        write_file(&existing_file, b"pre-existing");
        let extra_dir = dir.path().join("extra");
        write_file(&extra_dir.join("keep.txt"), b"keep");
        write_file(&extra_dir.join("drop.log"), b"drop");

        let filter = CreateFilter {
            exclude: vec!["*.log".into()],
            respect_gitignore: false,
        };

        for (ext, fmt) in [
            ("zip", crate::Format::Zip),
            ("tar.gz", crate::Format::TarGz),
        ] {
            let arc = dir.path().join(format!("existing.{ext}"));
            crate::create(
                &arc,
                std::slice::from_ref(&existing_file),
                &crate::CreateOptions::new(fmt),
                None,
            )
            .unwrap();
            let add_opts = crate::CreateOptions {
                format: fmt,
                level: crate::Level::Store,
                password: None,
                split_size: None,
                filter: filter.clone(),
            };
            crate::add(&arc, std::slice::from_ref(&extra_dir), &add_opts, None).unwrap();
            let names = list_paths(&arc);
            assert_eq!(names, vec!["extra/keep.txt", "old.log"], "format={ext}");
        }
    }

    #[test]
    fn unrelated_and_bare_negations_do_not_disable_dir_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        write_file(&proj.join("src/main.rs"), b"ok");
        write_file(&proj.join("src/keep.txt"), b"keep");
        write_file(&proj.join("node_modules/pkg/index.js"), b"skip");
        write_file(&proj.join("node_modules/important.log"), b"skip");
        write_file(&proj.join("logs/debug.log"), b"skip");
        write_file(&proj.join("logs/important.log"), b"keep");

        let mut filter = CreateFilter::new().with_preset(ExcludePreset::Frontend);
        filter.extend_excludes(vec![
            "!important.log".into(),
            "!src/keep.txt".into(),
            "logs/".into(),
            "!logs/important.log".into(),
        ]);

        // Prove `node_modules` is still pruned without calling `read_dir`.
        #[cfg(unix)]
        let _restore_perm = {
            use std::os::unix::fs::PermissionsExt;
            let nm = proj.join("node_modules");
            let orig = std::fs::metadata(&nm).unwrap().permissions();
            let mut locked = orig.clone();
            locked.set_mode(0o000);
            std::fs::set_permissions(&nm, locked).unwrap();
            struct Restore(std::path::PathBuf, std::fs::Permissions);
            impl Drop for Restore {
                fn drop(&mut self) {
                    let _ = std::fs::set_permissions(&self.0, self.1.clone());
                }
            }
            Restore(nm, orig)
        };

        let items = crate::formats::collect_inputs_filtered(&[proj], &filter).unwrap();
        let mut rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        rels.sort();
        assert_eq!(
            rels,
            vec![
                "proj/logs/important.log",
                "proj/src/keep.txt",
                "proj/src/main.rs",
            ]
        );
    }

    #[test]
    fn trailing_globstar_does_not_match_same_named_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        // Regular files named `dist` and `a/b` must NOT be excluded by `dist/**` / `a/b/**`.
        write_file(&root.join("dist"), b"file named dist");
        write_file(&root.join("a/b"), b"file named b");
        write_file(&root.join("a/keep.txt"), b"keep");
        // Anchored `dist/**` matches root `dist/...`, not `sub/dist/...`;
        // `**/cache/**` matches at any depth while keeping a file named `cache`.
        write_file(&root.join("sub/dist/bundle.js"), b"keep");
        write_file(&root.join("sub/cache"), b"file named cache");
        write_file(&root.join("nested/cache/item.bin"), b"skip");
        write_file(&root.join("x/y/z.txt"), b"skip");

        let filter = CreateFilter {
            exclude: vec![
                "dist/**".into(),
                "a/b/**".into(),
                "**/cache/**".into(),
                "x/y/**".into(),
            ],
            respect_gitignore: false,
        };
        let state = FilterState::new(&filter);
        assert!(!state.is_file_excluded("dist", false, false));
        assert!(!state.is_file_excluded("a/b", false, false));
        assert!(!state.is_file_excluded("sub/cache", false, false));
        assert!(state.is_file_excluded("dist/bundle.js", false, false));
        assert!(state.is_file_excluded("a/b/child.txt", false, false));
        assert!(state.is_file_excluded("sub/cache/item.bin", false, false));
        assert_eq!(state.classify_dir("dist", false, false).0, DirAction::Prune);
        assert_eq!(state.classify_dir("a/b", false, false).0, DirAction::Prune);
        assert_eq!(
            state.classify_dir("sub/cache", false, false).0,
            DirAction::Prune
        );

        let items = crate::formats::collect_inputs_filtered(&[root], &filter).unwrap();
        let mut rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        rels.sort();
        assert_eq!(
            rels,
            vec![
                "repo/a/b",
                "repo/a/keep.txt",
                "repo/dist",
                "repo/sub/cache",
                "repo/sub/dist/bundle.js",
            ]
        );
    }

    #[test]
    fn os_clutter_matches_windows_metadata_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pics");
        write_file(&root.join("photo.jpg"), b"img");
        write_file(&root.join("Desktop.ini"), b"skip");
        write_file(&root.join("sub/DESKTOP.INI"), b"skip");
        write_file(&root.join("thumbs.db"), b"skip");
        write_file(&root.join("sub/THUMBS.DB"), b"skip");
        write_file(&root.join(".DS_Store"), b"skip");
        write_file(&root.join("._photo.jpg"), b"skip");

        let filter = CreateFilter::new().with_preset(ExcludePreset::OsClutter);
        let items = crate::formats::collect_inputs_filtered(&[root], &filter).unwrap();
        let rels: Vec<String> = items.into_iter().map(|i| i.rel).collect();
        assert_eq!(rels, vec!["pics/photo.jpg"]);
    }
}
