//! Choosing *which* entries an operation touches.
//!
//! Every format used to carry its own copy of `include.iter().any(|p|
//! name.contains(p))`, which meant "extract `docs/a.txt`" also extracted
//! `other/docs/a.txt.bak`, and there was no way to ask for one exact entry —
//! the thing a GUI needs when the user ticks three rows out of a thousand.
//!
//! So selection lives here, once, with the mode spelled out by the caller.

use std::borrow::Cow;
use std::cmp::Ordering;

/// How a pattern is compared against an entry's path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    /// A pattern containing `*` or `?` is a glob over the whole path;
    /// anything else is a substring match. This is the forgiving mode a
    /// human types into a CLI.
    #[default]
    Auto,
    /// The pattern is a complete entry path — `docs/a.txt` matches that entry
    /// and nothing else. A pattern naming a directory (`docs`) also takes
    /// everything under it, since that is what selecting a folder means.
    Exact,
}

/// Decides whether an entry is included in an operation.
#[derive(Debug, Clone)]
pub struct Selector {
    patterns: Vec<String>,
    /// Normalized patterns in `MatchMode::Exact` that explicitly target OS
    /// clutter paths, retained separately so ancestor-directory pruning of
    /// `patterns` (required for `partition_point`) never drops explicit clutter
    /// selections like `["project", "project/.DS_Store"]`.
    explicit_clutter: Vec<String>,
    mode: MatchMode,
    exclude_clutter: bool,
}

impl Selector {
    pub fn new(patterns: &[String], mode: MatchMode) -> Self {
        let mut normalized: Vec<String> = patterns
            .iter()
            .map(|p| normalize_cow(p).into_owned())
            .collect();
        let mut explicit_clutter = Vec::new();
        match mode {
            MatchMode::Exact => {
                explicit_clutter = normalized
                    .iter()
                    .filter(|p| crate::is_clutter_path(p))
                    .cloned()
                    .collect();
                if explicit_clutter.len() > 1 {
                    prune_covered_exact(&mut explicit_clutter);
                }
                if normalized.len() > 1 {
                    prune_covered_exact(&mut normalized);
                }
            }
            MatchMode::Auto if normalized.len() > 1 => {
                normalized.sort_unstable();
                normalized.dedup();
            }
            _ => {}
        }
        Self {
            patterns: normalized,
            explicit_clutter,
            mode,
            exclude_clutter: false,
        }
    }

    /// Exclude OS metadata/clutter entries (`__MACOSX`, `.DS_Store`, `._*`,
    /// `Thumbs.db`, `desktop.ini`) unless a matching pattern explicitly targets
    /// a clutter path.
    pub(crate) fn without_clutter(mut self) -> Self {
        self.exclude_clutter = true;
        self
    }

    /// No patterns and no implicit exclusions means "everything".
    pub fn matches_everything(&self) -> bool {
        self.patterns.is_empty() && !self.exclude_clutter
    }

    /// Whether a directory path can be pruned outright because it is OS clutter
    /// and no explicit include pattern targets anything inside it.
    pub(crate) fn prunes_clutter_dir(&self, dir_path: &str) -> bool {
        if !self.exclude_clutter || !crate::is_clutter_path(dir_path) {
            return false;
        }
        if self.patterns.is_empty() {
            return true;
        }
        let dir = normalize_cow(dir_path);
        match self.mode {
            MatchMode::Auto => !self
                .patterns
                .iter()
                .any(|p| is_explicit_clutter_auto_pattern(p)),
            MatchMode::Exact => !self
                .explicit_clutter
                .iter()
                .any(|p| exact_match(p, &dir) || exact_match(&dir, p)),
        }
    }

    pub fn matches(&self, entry_path: &str) -> bool {
        let is_clutter = self.exclude_clutter && crate::is_clutter_path(entry_path);
        if self.patterns.is_empty() {
            return !is_clutter;
        }
        let path = normalize_cow(entry_path);
        match self.mode {
            MatchMode::Auto => {
                if is_clutter {
                    self.patterns
                        .iter()
                        .any(|p| is_explicit_clutter_auto_pattern(p) && auto_match(p, &path))
                } else {
                    self.patterns.iter().any(|p| auto_match(p, &path))
                }
            }
            MatchMode::Exact => {
                if is_clutter {
                    if self.explicit_clutter.len() == 1 {
                        return exact_match(&self.explicit_clutter[0], &path);
                    }
                    if self.explicit_clutter.is_empty() {
                        return false;
                    }
                    let idx = self
                        .explicit_clutter
                        .partition_point(|p| cmp_path_order(p, &path) != Ordering::Greater);
                    return idx > 0 && exact_match(&self.explicit_clutter[idx - 1], &path);
                }
                if self.patterns.len() == 1 {
                    exact_match(&self.patterns[0], &path)
                } else {
                    let idx = self
                        .patterns
                        .partition_point(|p| cmp_path_order(p, &path) != Ordering::Greater);
                    idx > 0 && exact_match(&self.patterns[idx - 1], &path)
                }
            }
        }
    }
}

/// Sort with `/` ordered before all other bytes so every directory's descendants
/// form a contiguous interval right after the directory, allowing single-pass
/// pruning of covered entries and O(log M) lookup.
fn prune_covered_exact(normalized: &mut Vec<String>) {
    normalized.sort_unstable_by(|a, b| cmp_path_order(a, b));
    let mut keep = 0usize;
    for i in 0..normalized.len() {
        if keep > 0 && exact_match(&normalized[keep - 1], &normalized[i]) {
            continue;
        }
        if keep != i {
            normalized.swap(keep, i);
        }
        keep += 1;
    }
    normalized.truncate(keep);
}

/// Return `true` when an `Auto`-mode substring or glob pattern explicitly targets
/// OS clutter (`__MACOSX`, `.DS_Store`, `Thumbs.db`, `desktop.ini`, or segment-leading
/// `._*`), while leaving generic patterns like `"*"`, `"*.txt"`, `".*"`, `"*.db"`,
/// `"*.ini"`, and `"project"` excluding clutter.
fn is_explicit_clutter_auto_pattern(pattern: &str) -> bool {
    if crate::is_clutter_path(pattern) {
        return true;
    }
    let lower = pattern.to_ascii_lowercase();
    if ["__macosx", "ds_store", "thumbs.db", "desktop.ini"]
        .iter()
        .any(|kw| lower.contains(kw))
    {
        return true;
    }
    pattern.match_indices("._").any(|(idx, _)| {
        idx == 0 || matches!(pattern.as_bytes()[idx - 1], b'/' | b'\\' | b'*' | b'?')
    })
}

/// Entry paths and patterns are compared in one spelling: forward slashes, no
/// `./` prefix, no trailing slash. Borrows without allocating in the common case.
fn normalize_cow(s: &str) -> Cow<'_, str> {
    if s.contains('\\') {
        let replaced = s.replace('\\', "/");
        let start = usize::from(replaced.starts_with("./")) * 2;
        let end = start + replaced[start..].trim_end_matches('/').len();
        if start == 0 && end == replaced.len() {
            Cow::Owned(replaced)
        } else {
            Cow::Owned(replaced[start..end].to_string())
        }
    } else {
        Cow::Borrowed(s.strip_prefix("./").unwrap_or(s).trim_end_matches('/'))
    }
}

/// Total order where end-of-string < `'/'` < every other byte.
/// This keeps `dir` and `dir/...` contiguous even when siblings like `dir-old`
/// or `dir.bak` exist (`'-'` and `'.'` are `< '/'` in ASCII).
fn cmp_path_order(a: &str, b: &str) -> Ordering {
    for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        if x != y {
            return match (x, y) {
                (b'/', _) => Ordering::Less,
                (_, b'/') => Ordering::Greater,
                _ => x.cmp(&y),
            };
        }
    }
    a.len().cmp(&b.len())
}

fn auto_match(pattern: &str, path: &str) -> bool {
    if pattern.contains(['*', '?']) {
        glob_match(pattern, path)
    } else {
        path.contains(pattern)
    }
}

fn exact_match(pattern: &str, path: &str) -> bool {
    path.strip_prefix(pattern)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Glob match supporting `*` (any run of characters, `/` included) and `?`
/// (exactly one). Iterative backtracking — no regex, no extra dependency, zero allocations.
///
/// `*` deliberately crosses `/`, so `*.txt` finds a text file at any depth.
/// That is what someone typing a pattern into an archiver means by it.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        let p = pattern.as_bytes();
        let t = text.as_bytes();
        let (mut pi, mut ti) = (0usize, 0usize);
        // Where to resume from if the current `*` guess turns out to be wrong.
        let (mut star, mut resume) = (usize::MAX, 0usize);

        while ti < t.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star = pi;
                resume = ti;
                pi += 1;
            } else if star != usize::MAX {
                // Backtrack: let the last `*` swallow one more character.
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
            if pc == '?' || pc == tc {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(pats: &[&str], mode: MatchMode) -> Selector {
        Selector::new(
            &pats.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            mode,
        )
    }

    #[test]
    fn without_clutter_skips_os_junk_unless_explicitly_targeted() {
        let all = sel(&[], MatchMode::Auto).without_clutter();
        assert!(!all.matches_everything());
        assert!(all.matches("project/readme.md"));
        assert!(all.matches("project/.gitignore"));
        assert!(!all.matches("__MACOSX"));
        assert!(!all.matches("__MACOSX/"));
        assert!(!all.matches("__MACOSX/project/._readme.md"));
        assert!(!all.matches("project/__MACOSX/x"));
        assert!(!all.matches(".DS_Store"));
        assert!(!all.matches("project/.DS_Store"));
        assert!(!all.matches("project/._readme.md"));
        assert!(!all.matches("project/Thumbs.db"));
        assert!(!all.matches("project/THUMBS.DB"));
        assert!(!all.matches("project/desktop.ini"));
        assert!(!all.matches("project/Desktop.ini"));
        assert!(all.prunes_clutter_dir("__MACOSX"));
        assert!(all.prunes_clutter_dir("project/__MACOSX"));
        assert!(!all.prunes_clutter_dir("project"));

        let folder = sel(&["project"], MatchMode::Exact).without_clutter();
        assert!(folder.matches("project/readme.md"));
        assert!(!folder.matches("project/.DS_Store"));
        assert!(!folder.matches("project/._readme.md"));
        assert!(!folder.matches("project/Thumbs.db"));
        assert!(folder.prunes_clutter_dir("project/__MACOSX"));

        let wildcard = sel(&["*.txt"], MatchMode::Auto).without_clutter();
        assert!(wildcard.matches("project/a.txt"));
        assert!(!wildcard.matches("project/._a.txt"));
        assert!(!wildcard.matches("__MACOSX/project/._a.txt"));

        let explicit_file = sel(&["project/.DS_Store"], MatchMode::Exact).without_clutter();
        assert!(explicit_file.matches("project/.DS_Store"));
        assert!(!explicit_file.matches("project/readme.md"));

        let explicit_dir = sel(&["__MACOSX/project/._a.txt"], MatchMode::Exact).without_clutter();
        assert!(!explicit_dir.prunes_clutter_dir("__MACOSX"));
        assert!(explicit_dir.matches("__MACOSX/project/._a.txt"));

        // Exact mode: selecting both a parent directory and an explicit clutter child
        // must keep the explicit clutter entry without pulling in unselected clutter.
        let parent_and_ds =
            sel(&["project", "project/.DS_Store"], MatchMode::Exact).without_clutter();
        assert!(parent_and_ds.matches("project/readme.md"));
        assert!(parent_and_ds.matches("project/.DS_Store"));
        assert!(!parent_and_ds.matches("project/._readme.md"));
        assert!(!parent_and_ds.matches("project/Thumbs.db"));
        assert!(parent_and_ds.prunes_clutter_dir("project/__MACOSX"));

        let parent_and_mac =
            sel(&["project", "project/__MACOSX/a"], MatchMode::Exact).without_clutter();
        assert!(parent_and_mac.matches("project/readme.md"));
        assert!(parent_and_mac.matches("project/__MACOSX/a"));
        assert!(!parent_and_mac.matches("project/__MACOSX/b"));
        assert!(!parent_and_mac.matches("project/.DS_Store"));
        assert!(!parent_and_mac.prunes_clutter_dir("project/__MACOSX"));
        assert!(parent_and_mac.prunes_clutter_dir("project/__MACOSX/other"));

        // Multiple explicit clutter entries under the same parent stay intact,
        // and selecting a clutter directory covers its descendants.
        let parent_and_multi = sel(
            &[
                "project",
                "project/__MACOSX",
                "project/__MACOSX/a",
                "project/.DS_Store",
                "project/sub/Thumbs.db",
            ],
            MatchMode::Exact,
        )
        .without_clutter();
        assert!(parent_and_multi.matches("project/readme.md"));
        assert!(parent_and_multi.matches("project/__MACOSX/a"));
        assert!(parent_and_multi.matches("project/__MACOSX/b"));
        assert!(parent_and_multi.matches("project/.DS_Store"));
        assert!(parent_and_multi.matches("project/sub/Thumbs.db"));
        assert!(!parent_and_multi.matches("project/desktop.ini"));
        assert!(!parent_and_multi.prunes_clutter_dir("project/__MACOSX"));
        assert!(!parent_and_multi.prunes_clutter_dir("project/__MACOSX/nested"));

        // Auto mode: explicit clutter substrings and wildcards match corresponding clutter.
        for (pat, hit, miss) in [
            ("*.DS_Store", "project/.DS_Store", "project/Thumbs.db"),
            ("*Thumbs.db", "project/Thumbs.db", "project/.DS_Store"),
            ("DS_Store", "project/.DS_Store", "project/._a.txt"),
            ("__MACOSX*", "__MACOSX/project/._a.txt", "project/.DS_Store"),
            ("*._*", "project/._a.txt", "project/.DS_Store"),
            ("*/._*", "__MACOSX/project/._a.txt", "project/Thumbs.db"),
            ("desktop.ini", "project/desktop.ini", "project/Thumbs.db"),
        ] {
            let s = sel(&[pat], MatchMode::Auto).without_clutter();
            assert!(s.matches(hit), "auto pat={pat:?} should match {hit:?}");
            assert!(
                !s.matches(miss),
                "auto pat={pat:?} should not match {miss:?}"
            );
        }
        assert!(!sel(&["*._*"], MatchMode::Auto)
            .without_clutter()
            .prunes_clutter_dir("__MACOSX"));
        assert!(!sel(&["__MACOSX*"], MatchMode::Auto)
            .without_clutter()
            .prunes_clutter_dir("__MACOSX"));

        // Auto mode: generic patterns must still exclude clutter.
        for pat in [
            "*", "*.*", ".*", "*.txt", "*.db", "*.ini", "project", "foo._bar",
        ] {
            let s = sel(&[pat], MatchMode::Auto).without_clutter();
            assert!(!s.matches("project/.DS_Store"), "generic pat={pat:?}");
            assert!(!s.matches("project/._a.txt"), "generic pat={pat:?}");
            assert!(!s.matches("project/Thumbs.db"), "generic pat={pat:?}");
            assert!(!s.matches("project/desktop.ini"), "generic pat={pat:?}");
            assert!(
                !s.matches("__MACOSX/project/._a.txt"),
                "generic pat={pat:?}"
            );
            assert!(s.prunes_clutter_dir("__MACOSX"), "generic pat={pat:?}");
        }

        // Mixed Auto patterns: explicit clutter pattern only unlocks matching clutter.
        let mixed_auto = sel(&["project", "DS_Store"], MatchMode::Auto).without_clutter();
        assert!(mixed_auto.matches("project/readme.md"));
        assert!(mixed_auto.matches("project/.DS_Store"));
        assert!(!mixed_auto.matches("project/._readme.md"));
        assert!(!mixed_auto.matches("__MACOSX/project/._readme.md"));
    }

    #[test]
    fn empty_selector_takes_everything() {
        let s = sel(&[], MatchMode::Exact);
        assert!(s.matches_everything());
        assert!(s.matches("anything/at/all.txt"));
    }

    #[test]
    fn auto_mode_is_substring_until_a_wildcard_appears() {
        let s = sel(&["docs"], MatchMode::Auto);
        assert!(s.matches("docs/a.txt"));
        assert!(s.matches("other/docs/a.txt"));
        assert!(!s.matches("readme.md"));

        let g = sel(&["docs/*.txt"], MatchMode::Auto);
        assert!(g.matches("docs/a.txt"));
        assert!(!g.matches("other/docs/a.txt"));
    }

    #[test]
    fn exact_mode_does_not_over_match() {
        let s = sel(&["docs/a.txt"], MatchMode::Exact);
        assert!(s.matches("docs/a.txt"));
        // The old substring behaviour matched all three of these.
        assert!(!s.matches("docs/a.txt.bak"));
        assert!(!s.matches("backup/docs/a.txt"));
        assert!(!s.matches("docs/a.tx"));
    }

    #[test]
    fn exact_mode_takes_a_selected_directory_whole() {
        let s = sel(&["docs"], MatchMode::Exact);
        assert!(s.matches("docs"));
        assert!(s.matches("docs/a.txt"));
        assert!(s.matches("docs/deep/b.txt"));
        assert!(!s.matches("docsx/a.txt"));
    }

    #[test]
    fn separators_and_trailing_slashes_do_not_matter() {
        let s = sel(&["docs/"], MatchMode::Exact);
        assert!(s.matches("docs/a.txt"));
        // Archives written on Windows can store backslashes.
        assert!(s.matches("docs\\a.txt"));
        assert!(sel(&["./docs/a.txt"], MatchMode::Exact).matches("docs/a.txt"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.txt", "a/b/c.txt"));
        assert!(glob_match("src/*/f0001?.txt", "src/d001/f00010.txt"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("*.txt", "a/b/c.md"));
        assert!(!glob_match("src/?.txt", "src/ab.txt"));
        // A trailing run of stars must still match the empty remainder.
        assert!(glob_match("abc***", "abc"));
        // Non-ASCII is matched per character, not per byte.
        assert!(glob_match("cjk/??.txt", "cjk/中文.txt"));
        assert!(glob_match("cjk/*文.txt", "cjk/测试中文.txt"));
        assert!(!glob_match("cjk/?.txt", "cjk/中文.txt"));
        assert!(glob_match("a*文*z", "a中b文c文z"));
        assert!(glob_match("emoji/?.txt", "emoji/😀.txt"));
    }

    fn ref_normalize(s: &str) -> String {
        let s = s.replace('\\', "/");
        let s = s.strip_prefix("./").unwrap_or(&s);
        s.trim_end_matches('/').to_string()
    }

    fn ref_matches(patterns: &[String], mode: MatchMode, entry_path: &str) -> bool {
        if patterns.is_empty() {
            return true;
        }
        let path = ref_normalize(entry_path);
        patterns.iter().any(|raw| {
            let p = ref_normalize(raw);
            match mode {
                MatchMode::Auto => {
                    if p.contains('*') || p.contains('?') {
                        glob_match(&p, &path)
                    } else {
                        path.contains(&p)
                    }
                }
                MatchMode::Exact => path == p || path.starts_with(&format!("{p}/")),
            }
        })
    }

    #[test]
    fn exact_differential_matches_reference_across_tricky_boundaries() {
        let corpus = [
            "",
            "/",
            "./",
            "/a",
            "/a/b",
            "a",
            "a/",
            "a/b",
            "a/b/c",
            "a/b-2",
            "a/b.txt",
            "a-old",
            "a-old/x.txt",
            "a.bak",
            "a.bak/y.txt",
            "a_extra",
            "a2",
            "docs",
            "docs/",
            "docs/a.txt",
            "docs\\sub\\b.txt",
            "./docs/sub/c.txt",
            "docs-old",
            "docs-old/a.txt",
            "docs.txt",
            "docs2",
            "docs2/a.txt",
            "docs/a.txt.bak",
            "backup/docs/a.txt",
            "src/*.rs",
            "src/a.rs",
            "src/?.rs",
            "中文",
            "中文/文件.txt",
            "中文-备份/文件.txt",
            "中文2/文件.txt",
            "中文\\子目录\\a.txt",
            "././leading",
            "leading",
        ];
        let pattern_sets: Vec<Vec<String>> = vec![
            vec![],
            vec![""],
            vec!["/"],
            vec!["./"],
            vec!["docs"],
            vec!["docs", "docs/a.txt", "docs-old", "docs.txt", "docs/sub"],
            vec!["a", "a/b", "a/b/c", "a-old", "a.bak", "a_extra", "a2"],
            vec!["docs/", "./docs/sub/", "docs\\sub\\b.txt", "docs"],
            vec!["src/*.rs", "src/?.rs"],
            vec!["中文", "中文/文件.txt", "中文-备份"],
            vec!["", "/a", "a"],
            vec!["././leading"],
        ]
        .into_iter()
        .map(|s| s.into_iter().map(str::to_string).collect())
        .collect();

        for pats in &pattern_sets {
            for mode in [MatchMode::Exact, MatchMode::Auto] {
                let sel = Selector::new(pats, mode);
                for &path in &corpus {
                    assert_eq!(
                        sel.matches(path),
                        ref_matches(pats, mode, path),
                        "mismatch for mode={mode:?} pats={pats:?} path={path:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn exact_differential_large_selection_sets_1_to_10000() {
        let mut paths = Vec::with_capacity(500);
        for i in 0..500usize {
            paths.push(format!("dir_{:03}/sub/file_{:04}.txt", i / 10, i));
            if i % 10 == 0 {
                paths.push(format!("dir_{:03}-alt/file_{:04}.txt", i / 10, i));
                paths.push(format!("dir_{:03}.bak/file_{:04}.txt", i / 10, i));
            }
        }

        for m in [1usize, 10, 100, 1_000, 10_000] {
            let mut pats_hit = Vec::with_capacity(m);
            let mut pats_miss = Vec::with_capacity(m);
            let mut pats_mixed = Vec::with_capacity(m);
            for i in 0..m {
                pats_hit.push(paths[i % paths.len()].clone());
                pats_miss.push(format!("miss_{:04}/item_{:05}.bin", i % 50, i));
                if i % 3 == 0 {
                    pats_mixed.push(format!("dir_{:03}", i % 50));
                } else if i % 3 == 1 {
                    pats_mixed.push(paths[i % paths.len()].clone());
                } else {
                    pats_mixed.push(format!("miss_{:04}/item_{:05}.bin", i % 50, i));
                }
            }
            for pats in [&pats_hit, &pats_miss, &pats_mixed] {
                let sel = Selector::new(pats, MatchMode::Exact);
                // Sample deterministically so debug tests stay fast even for M=10,000.
                let ref_set: std::collections::HashSet<&str> =
                    pats.iter().map(|s| s.as_str()).collect();
                for p in paths.iter().step_by(if m >= 10_000 { 25 } else { 5 }) {
                    let expected = if pats.iter().any(|x| !x.contains('/')) {
                        ref_set.contains(p.as_str())
                            || p.split('/').next().is_some_and(|top| ref_set.contains(top))
                    } else {
                        ref_set.contains(p.as_str())
                    };
                    assert_eq!(sel.matches(p), expected, "M={m} path={p}");
                }
            }
        }
    }
}
