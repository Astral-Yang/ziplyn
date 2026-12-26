//! Flat arena-indexed directory tree for high-density virtualized archive browsing.
//!
//! Designed to build, sort, filter, and flatten 100,000+ entries with minimal heap
//! allocations (`nodes`, `path_arena`, and CSR `child_pool`) and zero `unsafe`.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use ziplark_core::{ArchiveEntry, MatchMode, Selector};

const FLAG_IS_DIR: u8 = 1 << 0;
const FLAG_ENCRYPTED: u8 = 1 << 1;
const FLAG_SPLIT: u8 = 1 << 2;
const FLAG_HAS_MODIFIED: u8 = 1 << 3;
const NO_DIR_SLOT: u32 = u32::MAX;

/// Column used for ordering sibling entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Modified,
    Size,
}

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortOrder {
    pub fn flip(self) -> Self {
        match self {
            SortOrder::Asc => SortOrder::Desc,
            SortOrder::Desc => SortOrder::Asc,
        }
    }
}

/// Compact 48-byte node in the archive hierarchy (index 0 is the synthetic root).
///
/// Normalized paths live contiguously in `ArchiveTree::path_arena` (indexed by
/// `u64` byte offsets to avoid 4 GiB limits), names are derived as the suffix
/// after the last `'/'`, and children live contiguously in `ArchiveTree::child_pool`.
#[derive(Debug, Clone, Copy)]
pub struct TreeNode {
    pub size: u64,
    modified_secs: i64,
    path_start: u64,
    path_end: u64,
    first_child: u32,
    child_count: u32,
    pub depth: u16,
    flags: u8,
}

impl TreeNode {
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.flags & FLAG_IS_DIR != 0
    }

    #[inline]
    pub fn encrypted(&self) -> bool {
        self.flags & FLAG_ENCRYPTED != 0
    }

    #[inline]
    pub fn split(&self) -> bool {
        self.flags & FLAG_SPLIT != 0
    }

    #[inline]
    pub fn has_children(&self) -> bool {
        self.child_count > 0
    }

    #[inline]
    pub fn modified(&self) -> Option<i64> {
        (self.flags & FLAG_HAS_MODIFIED != 0).then_some(self.modified_secs)
    }

    fn set_meta(&mut self, entry: &ArchiveEntry) {
        self.size = entry.size;
        self.modified_secs = entry.modified.unwrap_or(0);
        let mut flags = 0u8;
        if entry.is_dir {
            flags |= FLAG_IS_DIR;
        }
        if entry.encrypted {
            flags |= FLAG_ENCRYPTED;
        }
        if entry.split {
            flags |= FLAG_SPLIT;
        }
        if entry.modified.is_some() {
            flags |= FLAG_HAS_MODIFIED;
        }
        self.flags = flags;
    }

    #[inline]
    fn path_in<'a>(&self, arena: &'a str) -> &'a str {
        &arena[self.path_start as usize..self.path_end as usize]
    }

    #[inline]
    fn name_in<'a>(&self, arena: &'a str) -> &'a str {
        let path = self.path_in(arena);
        path.rsplit('/').next().unwrap_or(path)
    }
}

/// Arena-backed archive tree with materialized visible row indices for `Ui::list`.
#[derive(Debug, Clone)]
pub struct ArchiveTree {
    nodes: Vec<TreeNode>,
    path_arena: String,
    child_pool: Vec<u32>,
    /// Stored only for nodes whose original archive path differs from the normalized path.
    raw_overrides: HashMap<u32, Box<str>>,
    dir_nodes: Vec<u32>,
    sidebar_collapsed: HashSet<u32>,
    scope_dir: Option<u32>,
    expanded: HashSet<u32>,
    selected: HashSet<u32>,
    visible_rows: Vec<u32>,
    matched_files: usize,
    total_files: usize,
    sort_col: SortColumn,
    sort_order: SortOrder,
    query: String,
}

impl Default for ArchiveTree {
    fn default() -> Self {
        Self::from_entries(&[])
    }
}

impl ArchiveTree {
    /// Build a flat indexed tree from `ziplark_core::ArchiveEntry` records.
    ///
    /// Safe to invoke on a background worker thread before handing the built tree
    /// to the UI thread.
    pub fn from_entries(entries: &[ArchiveEntry]) -> Self {
        let mut nodes = Vec::with_capacity(entries.len().saturating_add(16));
        let path_bytes_hint: usize = entries.iter().map(|e| e.path.len()).sum();
        let mut path_arena = String::with_capacity(path_bytes_hint);
        nodes.push(TreeNode {
            size: 0,
            modified_secs: 0,
            path_start: 0,
            path_end: 0,
            first_child: 0,
            child_count: 0,
            depth: 0,
            flags: FLAG_IS_DIR,
        });

        let mut dir_children: Vec<Vec<u32>> = vec![Vec::new()];
        let mut lookup: HashMap<(u32, String), u32> = HashMap::with_capacity(entries.len());
        let mut raw_overrides: HashMap<u32, Box<str>> = HashMap::new();
        let mut cur_path = String::new();
        let mut total_files = 0usize;

        for entry in entries {
            if !entry.is_dir {
                total_files += 1;
            }
            let normalized: Cow<'_, str> = if entry.path.contains('\\') {
                Cow::Owned(entry.path.replace('\\', "/"))
            } else {
                Cow::Borrowed(entry.path.as_str())
            };
            let mut parts = normalized
                .trim_start_matches("./")
                .split('/')
                .filter(|s| !s.is_empty())
                .peekable();
            if parts.peek().is_none() {
                continue;
            }

            let mut parent_idx = 0u32;
            cur_path.clear();
            let mut depth_idx = 0usize;

            while let Some(part) = parts.next() {
                if !cur_path.is_empty() {
                    cur_path.push('/');
                }
                cur_path.push_str(part);

                let is_last = parts.peek().is_none();
                let key = (parent_idx, part.to_string());
                let child_idx = if let Some(&existing) = lookup.get(&key) {
                    if is_last {
                        let node = &mut nodes[existing as usize];
                        node.set_meta(entry);
                        if entry.path != cur_path {
                            raw_overrides.insert(existing, entry.path.clone().into_boxed_str());
                        } else {
                            raw_overrides.remove(&existing);
                        }
                    }
                    existing
                } else {
                    let idx =
                        u32::try_from(nodes.len()).expect("archive tree exceeds u32 node capacity");
                    let path_start = path_arena.len() as u64;
                    path_arena.push_str(&cur_path);
                    let path_end = path_arena.len() as u64;

                    let mut node = TreeNode {
                        size: 0,
                        modified_secs: 0,
                        path_start,
                        path_end,
                        first_child: NO_DIR_SLOT,
                        child_count: 0,
                        depth: depth_idx.min(u16::MAX as usize) as u16,
                        flags: FLAG_IS_DIR,
                    };
                    if is_last {
                        node.set_meta(entry);
                        if entry.path != cur_path {
                            raw_overrides.insert(idx, entry.path.clone().into_boxed_str());
                        }
                    }
                    nodes.push(node);

                    let parent_slot = {
                        let p = &mut nodes[parent_idx as usize];
                        if p.first_child == NO_DIR_SLOT {
                            let slot = dir_children.len() as u32;
                            dir_children.push(Vec::new());
                            p.first_child = slot;
                            slot
                        } else {
                            p.first_child
                        }
                    };
                    dir_children[parent_slot as usize].push(idx);
                    lookup.insert(key, idx);
                    idx
                };
                parent_idx = child_idx;
                depth_idx += 1;
            }
        }
        drop(lookup);

        // Flatten per-directory child vectors into a single CSR `child_pool`.
        let total_links: usize = dir_children.iter().map(Vec::len).sum();
        let mut child_pool = Vec::with_capacity(total_links);
        for node in &mut nodes {
            if node.first_child != NO_DIR_SLOT {
                let slot = node.first_child as usize;
                let list = &dir_children[slot];
                let start = child_pool.len() as u32;
                let count = list.len() as u32;
                child_pool.extend_from_slice(list);
                node.first_child = start;
                node.child_count = count;
            } else {
                node.first_child = 0;
                node.child_count = 0;
            }
        }
        drop(dir_children);
        path_arena.shrink_to_fit();

        // Expand top-level directories initially when there are few of them,
        // matching upstream ergonomics while keeping huge flat archives tidy.
        let mut expanded = HashSet::new();
        let root_start = nodes[0].first_child as usize;
        let root_end = root_start + nodes[0].child_count as usize;
        let top_dirs: Vec<u32> = child_pool[root_start..root_end]
            .iter()
            .copied()
            .filter(|&idx| nodes[idx as usize].is_dir())
            .collect();
        if top_dirs.len() <= 8 {
            for dir_idx in top_dirs {
                expanded.insert(dir_idx);
            }
        }

        // Sidebar directory tree starts collapsed at every folder with subdirectories so only
        // level-1 (top-level) folders are shown initially, expanding deeper levels on demand.
        let mut sidebar_collapsed = HashSet::new();
        for idx in 1..nodes.len() {
            let node = &nodes[idx];
            if node.is_dir() && node.child_count > 0 {
                let s = node.first_child as usize;
                let e = s + node.child_count as usize;
                if child_pool[s..e].iter().any(|&c| nodes[c as usize].is_dir()) {
                    sidebar_collapsed.insert(idx as u32);
                }
            }
        }

        let mut tree = Self {
            nodes,
            path_arena,
            child_pool,
            raw_overrides,
            dir_nodes: Vec::new(),
            sidebar_collapsed,
            scope_dir: None,
            expanded,
            selected: HashSet::new(),
            visible_rows: Vec::new(),
            matched_files: total_files,
            total_files,
            sort_col: SortColumn::Name,
            sort_order: SortOrder::Asc,
            query: String::new(),
        };
        tree.sort_all();
        tree.rebuild_dir_index();
        tree.rebuild_visible();
        tree
    }

    pub fn dir_nodes(&self) -> &[u32] {
        &self.dir_nodes
    }

    #[inline]
    pub fn path(&self, idx: u32) -> &str {
        self.nodes[idx as usize].path_in(&self.path_arena)
    }

    #[inline]
    pub fn name(&self, idx: u32) -> &str {
        self.nodes[idx as usize].name_in(&self.path_arena)
    }

    #[inline]
    pub fn raw_path(&self, idx: u32) -> &str {
        if self.raw_overrides.is_empty() {
            return self.path(idx);
        }
        self.raw_overrides
            .get(&idx)
            .map_or_else(|| self.path(idx), Box::as_ref)
    }

    #[inline]
    pub fn children(&self, idx: u32) -> &[u32] {
        let node = &self.nodes[idx as usize];
        let start = node.first_child as usize;
        let end = start + node.child_count as usize;
        &self.child_pool[start..end]
    }

    /// Directories are always sorted ahead of files, so checking the first child is O(1).
    pub fn has_child_dirs(&self, idx: u32) -> bool {
        self.nodes.get(idx as usize).is_some_and(|n| {
            n.child_count > 0
                && self.nodes[self.child_pool[n.first_child as usize] as usize].is_dir()
        })
    }

    pub fn is_sidebar_expanded(&self, idx: u32) -> bool {
        !self.sidebar_collapsed.contains(&idx)
    }

    pub fn toggle_sidebar_expand(&mut self, idx: u32) {
        if !self.has_child_dirs(idx) {
            return;
        }
        if !self.sidebar_collapsed.remove(&idx) {
            self.sidebar_collapsed.insert(idx);
        }
        self.rebuild_dir_index();
    }

    pub fn scope_dir(&self) -> Option<u32> {
        self.scope_dir
    }

    /// Scope the right-hand file list to a specific folder from the sidebar (`None` = root).
    pub fn set_scope_dir(&mut self, dir_idx: Option<u32>) {
        if self.scope_dir == dir_idx {
            return;
        }
        self.scope_dir = dir_idx;
        if let Some(idx) = dir_idx {
            self.expanded.insert(idx);
        }
        self.rebuild_visible();
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
    }

    fn rebuild_dir_index(&mut self) {
        self.dir_nodes.clear();
        let mut stack: Vec<u32> = self.children(0).iter().copied().rev().collect();
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx as usize];
            if node.is_dir() {
                self.dir_nodes.push(idx);
                if !self.sidebar_collapsed.contains(&idx) {
                    for &child in self.children(idx).iter().rev() {
                        if self.nodes[child as usize].is_dir() {
                            stack.push(child);
                        }
                    }
                }
            }
        }
    }

    pub fn visible_rows(&self) -> &[u32] {
        &self.visible_rows
    }

    pub fn node(&self, idx: u32) -> &TreeNode {
        &self.nodes[idx as usize]
    }

    pub fn is_expanded(&self, idx: u32) -> bool {
        !self.query.trim().is_empty() || self.expanded.contains(&idx)
    }

    pub fn is_selected(&self, idx: u32) -> bool {
        self.selected.contains(&idx)
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn total_files(&self) -> usize {
        self.total_files
    }

    pub fn matched_files(&self) -> usize {
        self.matched_files
    }

    pub fn sort_column(&self) -> SortColumn {
        self.sort_col
    }

    pub fn sort_order(&self) -> SortOrder {
        self.sort_order
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_filtering(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Toggle directory expand/collapse and update the flat row index.
    pub fn toggle_expand(&mut self, idx: u32) {
        let node = &self.nodes[idx as usize];
        if !node.is_dir() || !node.has_children() {
            return;
        }
        if !self.expanded.remove(&idx) {
            self.expanded.insert(idx);
        }
        self.rebuild_visible();
    }

    /// Toggle row selection state.
    pub fn toggle_select(&mut self, idx: u32) {
        if !self.selected.remove(&idx) {
            self.selected.insert(idx);
        }
    }

    /// Select only `idx`, replacing any previous selection.
    pub fn select_only(&mut self, idx: u32) {
        self.selected.clear();
        self.selected.insert(idx);
    }

    /// Return the single selected node index if exactly one row is selected.
    pub fn single_selected(&self) -> Option<u32> {
        if self.selected.len() == 1 {
            self.selected.iter().next().copied()
        } else {
            None
        }
    }

    /// Select or deselect all currently visible rows.
    pub fn set_all_visible_selected(&mut self, select_all: bool) {
        if select_all {
            for &idx in &self.visible_rows {
                self.selected.insert(idx);
            }
        } else {
            self.selected.clear();
        }
    }

    /// Return archive-relative paths of all selected entries (original archive paths).
    pub fn selected_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .selected
            .iter()
            .map(|&idx| self.raw_path(idx).to_string())
            .collect();
        paths.sort();
        paths
    }

    /// Count descendant entries and sum uncompressed bytes starting from `roots`,
    /// stopping early as soon as `max_entries` or `max_bytes` is exceeded.
    pub fn exceeds_sync_limit(&self, roots: &[u32], max_entries: usize, max_bytes: u64) -> bool {
        let mut entries = 0usize;
        let mut bytes = 0u64;
        let mut stack: Vec<u32> = roots.to_vec();
        while let Some(idx) = stack.pop() {
            entries = entries.saturating_add(1);
            if entries > max_entries {
                return true;
            }
            let node = &self.nodes[idx as usize];
            if node.is_dir() {
                stack.extend_from_slice(self.children(idx));
            } else {
                bytes = bytes.saturating_add(node.size);
                if bytes > max_bytes {
                    return true;
                }
            }
        }
        false
    }

    /// Return the currently selected node indices.
    pub fn selected_indices(&self) -> Vec<u32> {
        self.selected.iter().copied().collect()
    }

    /// Resolve a normalized or raw entry path back to the archive's original raw path.
    pub fn raw_path_for(&self, candidate: &str) -> String {
        if !self.raw_overrides.is_empty() {
            for (&idx, raw) in &self.raw_overrides {
                if raw.as_ref() == candidate || self.path(idx) == candidate {
                    return raw.to_string();
                }
            }
        }
        candidate.to_string()
    }

    /// Reveal (expand ancestors, clear scope/filter if hidden) and select a single entry.
    pub fn reveal_and_select(&mut self, candidate: &str) -> Option<String> {
        let mut path = Vec::new();
        if !find_node_path(
            &self.nodes,
            &self.path_arena,
            &self.child_pool,
            &self.raw_overrides,
            0,
            candidate,
            &mut path,
        ) {
            return None;
        }
        let target_idx = *path.last()?;
        for &ancestor in &path[..path.len() - 1] {
            if ancestor != 0 {
                self.expanded.insert(ancestor);
            }
        }
        if let Some(scope) = self.scope_dir {
            if !path.contains(&scope) {
                self.scope_dir = None;
            }
        }
        if !self.query.trim().is_empty() {
            self.rebuild_visible();
            if !self.visible_rows.contains(&target_idx) {
                self.query.clear();
            }
        }
        self.rebuild_visible();
        self.select_only(target_idx);
        Some(self.raw_path(target_idx).to_string())
    }

    /// Update search query (substring or glob `*`/`?`) and recompute visible rows.
    pub fn set_query(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query.clear();
        self.query.push_str(query);
        self.rebuild_visible();
    }

    /// Toggle or switch sort column and re-sort siblings.
    pub fn set_sort(&mut self, col: SortColumn) {
        if self.sort_col == col {
            self.sort_order = self.sort_order.flip();
        } else {
            self.sort_col = col;
            self.sort_order = if col == SortColumn::Name {
                SortOrder::Asc
            } else {
                SortOrder::Desc
            };
        }
        self.sort_all();
        self.rebuild_dir_index();
        self.rebuild_visible();
    }

    fn sort_all(&mut self) {
        let col = self.sort_col;
        let order = self.sort_order;
        let nodes = &self.nodes;
        let arena = &self.path_arena;
        for node in nodes {
            if node.child_count < 2 {
                continue;
            }
            let start = node.first_child as usize;
            let end = start + node.child_count as usize;
            self.child_pool[start..end].sort_by(|&a, &b| {
                compare_nodes(&nodes[a as usize], &nodes[b as usize], arena, col, order)
            });
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible_rows.clear();
        let root_idx = self.scope_dir.unwrap_or(0);
        let trimmed = self.query.trim();
        if trimmed.is_empty() {
            self.matched_files = self.total_files;
            let mut stack: Vec<u32> = self.children(root_idx).iter().copied().rev().collect();
            while let Some(idx) = stack.pop() {
                self.visible_rows.push(idx);
                let node = &self.nodes[idx as usize];
                if node.is_dir() && node.has_children() && self.expanded.contains(&idx) {
                    for &child in self.children(idx).iter().rev() {
                        stack.push(child);
                    }
                }
            }
            return;
        }

        // Case-insensitive Auto selector (`*`/`?` -> glob, else substring).
        // Normalize query separators, leading `./`, and trailing `/` to match `matcher::Selector`.
        let norm_q = normalize_query(trimmed);
        let is_glob = norm_q.contains(['*', '?']);
        let lower_q = norm_q.to_lowercase();
        let matcher = if is_glob {
            FilterMatcher::Glob {
                selector: Selector::new(&[lower_q], MatchMode::Auto),
                query_ascii: norm_q.is_ascii(),
            }
        } else {
            FilterMatcher::Substring {
                lower_q,
                query_ascii: norm_q.is_ascii(),
            }
        };
        let mut lower_buf = String::new();
        let mut matched_files = 0usize;
        let root_node = &self.nodes[root_idx as usize];
        let root_start = root_node.first_child as usize;
        let root_end = root_start + root_node.child_count as usize;
        for &child in &self.child_pool[root_start..root_end] {
            filter_dfs(
                &self.nodes,
                &self.path_arena,
                &self.child_pool,
                child,
                &matcher,
                &mut lower_buf,
                &mut self.visible_rows,
                &mut matched_files,
            );
        }
        self.matched_files = matched_files;
    }
}

fn normalize_query(s: &str) -> Cow<'_, str> {
    if s.contains('\\') {
        let replaced = s.replace('\\', "/");
        let stripped = replaced
            .strip_prefix("./")
            .unwrap_or(&replaced)
            .trim_end_matches('/');
        Cow::Owned(stripped.to_string())
    } else {
        Cow::Borrowed(s.strip_prefix("./").unwrap_or(s).trim_end_matches('/'))
    }
}

enum FilterMatcher {
    Substring {
        lower_q: String,
        query_ascii: bool,
    },
    Glob {
        selector: Selector,
        query_ascii: bool,
    },
}

impl FilterMatcher {
    #[inline]
    fn matches(&self, path: &str, lower_buf: &mut String) -> bool {
        match self {
            FilterMatcher::Substring {
                lower_q,
                query_ascii,
            } => {
                if *query_ascii && path.is_ascii() {
                    contains_ascii_ci(path.as_bytes(), lower_q.as_bytes())
                } else {
                    fill_lowercase(path, lower_buf);
                    lower_buf.contains(lower_q.as_str())
                }
            }
            FilterMatcher::Glob {
                selector,
                query_ascii,
            } => {
                let _ = query_ascii;
                fill_lowercase(path, lower_buf);
                selector.matches(lower_buf.as_str())
            }
        }
    }
}

#[inline]
fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

#[inline]
fn fill_lowercase(src: &str, buf: &mut String) {
    buf.clear();
    if src.is_ascii() {
        buf.reserve(src.len());
        for &b in src.as_bytes() {
            buf.push(b.to_ascii_lowercase() as char);
        }
    } else {
        for ch in src.chars() {
            for lc in ch.to_lowercase() {
                buf.push(lc);
            }
        }
    }
}

fn compare_nodes(
    a: &TreeNode,
    b: &TreeNode,
    arena: &str,
    col: SortColumn,
    order: SortOrder,
) -> Ordering {
    // Directories always come first, regardless of ascending/descending sort.
    if a.is_dir() != b.is_dir() {
        return if a.is_dir() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let primary = match col {
        SortColumn::Name => cmp_ascii_ci(a.name_in(arena), b.name_in(arena)),
        SortColumn::Size => a.size.cmp(&b.size),
        SortColumn::Modified => a.modified().unwrap_or(0).cmp(&b.modified().unwrap_or(0)),
    };
    let ordered = match order {
        SortOrder::Asc => primary,
        SortOrder::Desc => primary.reverse(),
    };
    if ordered == Ordering::Equal {
        cmp_ascii_ci(a.name_in(arena), b.name_in(arena))
    } else {
        ordered
    }
}

fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    for (ca, cb) in a.chars().zip(b.chars()) {
        let la = ca.to_ascii_lowercase();
        let lb = cb.to_ascii_lowercase();
        match la.cmp(&lb) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    a.len().cmp(&b.len())
}

/// Find the index path from `idx` down to the node matching `candidate`.
fn find_node_path(
    nodes: &[TreeNode],
    arena: &str,
    child_pool: &[u32],
    raw_overrides: &HashMap<u32, Box<str>>,
    idx: u32,
    candidate: &str,
    path: &mut Vec<u32>,
) -> bool {
    path.push(idx);
    if idx != 0 {
        let norm = nodes[idx as usize].path_in(arena);
        let raw = raw_overrides.get(&idx).map_or(norm, Box::as_ref);
        if raw == candidate || norm == candidate {
            return true;
        }
    }
    let node = &nodes[idx as usize];
    let start = node.first_child as usize;
    let end = start + node.child_count as usize;
    for &child in &child_pool[start..end] {
        if find_node_path(
            nodes,
            arena,
            child_pool,
            raw_overrides,
            child,
            candidate,
            path,
        ) {
            return true;
        }
    }
    path.pop();
    false
}

/// Depth-first filter returning whether `idx` or any descendant matched.
#[allow(clippy::too_many_arguments)]
fn filter_dfs(
    nodes: &[TreeNode],
    arena: &str,
    child_pool: &[u32],
    idx: u32,
    matcher: &FilterMatcher,
    lower_buf: &mut String,
    out: &mut Vec<u32>,
    matched_files: &mut usize,
) -> bool {
    let node = &nodes[idx as usize];
    if idx == 0 {
        let start = node.first_child as usize;
        let end = start + node.child_count as usize;
        let mut any = false;
        for &child in &child_pool[start..end] {
            any |= filter_dfs(
                nodes,
                arena,
                child_pool,
                child,
                matcher,
                lower_buf,
                out,
                matched_files,
            );
        }
        return any;
    }

    let self_matches = matcher.matches(node.path_in(arena), lower_buf);
    if !node.is_dir() {
        if self_matches {
            *matched_files += 1;
            out.push(idx);
            return true;
        }
        return false;
    }

    let pos = out.len();
    out.push(idx);
    let start = node.first_child as usize;
    let end = start + node.child_count as usize;
    let mut child_matched = false;
    for &child in &child_pool[start..end] {
        child_matched |= filter_dfs(
            nodes,
            arena,
            child_pool,
            child,
            matcher,
            lower_buf,
            out,
            matched_files,
        );
    }
    if child_matched || self_matches {
        true
    } else {
        out.truncate(pos);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn entry(path: &str, is_dir: bool, size: u64, modified: Option<i64>) -> ArchiveEntry {
        ArchiveEntry {
            path: path.to_string(),
            is_dir,
            size,
            compressed_size: Some(size / 2),
            encrypted: false,
            modified,
            crc32: None,
            split: false,
        }
    }

    #[test]
    fn builds_sorts_expands_and_filters_tree() {
        let entries = vec![
            entry("docs/readme.md", false, 1200, Some(200)),
            entry("docs/guide.txt", false, 300, Some(500)),
            entry("src/main.rs", false, 4096, Some(100)),
            entry("Cargo.toml", false, 250, Some(300)),
        ];
        let mut tree = ArchiveTree::from_entries(&entries);
        assert_eq!(tree.total_files(), 4);
        // Top-level dirs `docs`, `src` are expanded by default -> 2 dirs + 4 files = 6 rows.
        assert_eq!(tree.visible_rows().len(), 6);
        assert_eq!(tree.name(tree.visible_rows()[0]), "docs");

        // Collapse `docs`.
        let docs_idx = tree.visible_rows()[0];
        tree.toggle_expand(docs_idx);
        assert_eq!(tree.visible_rows().len(), 4);

        // Sort by size descending -> directories still first, Cargo.toml last.
        tree.set_sort(SortColumn::Size);
        assert_eq!(tree.sort_column(), SortColumn::Size);
        assert_eq!(tree.sort_order(), SortOrder::Desc);

        // Glob filter finds nested `.txt` even when parent dir is collapsed.
        tree.set_query("*.txt");
        assert_eq!(tree.matched_files(), 1);
        let paths: Vec<&str> = tree.visible_rows().iter().map(|&i| tree.path(i)).collect();
        assert_eq!(paths, vec!["docs", "docs/guide.txt"]);
    }

    #[test]
    fn preserves_raw_path_overrides_and_case_insensitive_unicode_filter() {
        let entries = vec![
            entry(r"./docs\README.md", false, 100, Some(1)),
            entry("资料/说明.TXT", false, 200, None),
            entry("plain.txt", false, 50, Some(2)),
        ];
        let mut tree = ArchiveTree::from_entries(&entries);
        assert_eq!(tree.raw_path_for("docs/README.md"), r"./docs\README.md");
        assert_eq!(tree.raw_path_for(r"./docs\README.md"), r"./docs\README.md");
        assert_eq!(tree.raw_path_for("plain.txt"), "plain.txt");

        tree.set_query("readme");
        assert_eq!(tree.matched_files(), 1);
        tree.set_query("说明.txt");
        assert_eq!(tree.matched_files(), 1);
        assert_eq!(
            tree.reveal_and_select("docs/README.md").as_deref(),
            Some(r"./docs\README.md")
        );
        assert_eq!(tree.selected_paths(), vec![r"./docs\README.md".to_string()]);
        assert_eq!(std::mem::size_of::<TreeNode>(), 48);
    }

    #[test]
    fn normalizes_search_queries_matching_selector_semantics() {
        let entries = vec![
            entry("docs/ABC.txt", false, 1, None),
            entry("ΟΣ.txt", false, 1, None),
        ];
        let mut tree = ArchiveTree::from_entries(&entries);
        for (q, expected) in [
            (r"docs\ABC", 1),
            ("./docs", 1),
            ("docs/ABC.txt/", 1),
            (r"docs\*.txt", 1),
            ("./docs/*.txt", 1),
            ("ABC", 1),
            ("ΟΣ", 0), // Matches baseline `char::to_lowercase` Greek final-sigma behavior.
        ] {
            tree.set_query(q);
            assert_eq!(tree.matched_files(), expected, "query={q:?}");
        }
    }

    #[test]
    fn handles_100k_entries_promptly() {
        let mut entries = Vec::with_capacity(100_000);
        for d in 0..100 {
            for f in 0..1_000 {
                entries.push(entry(
                    &format!("bucket_{d:03}/file_{f:04}.txt"),
                    false,
                    (f as u64) * 17,
                    Some(1_700_000_000 + f as i64),
                ));
            }
        }
        let t0 = Instant::now();
        let mut tree = ArchiveTree::from_entries(&entries);
        let build_ms = t0.elapsed().as_millis();
        assert_eq!(tree.total_files(), 100_000);
        // 100 top-level dirs (>8), so initially collapsed -> 100 visible rows.
        assert_eq!(tree.visible_rows().len(), 100);

        let t1 = Instant::now();
        tree.set_query("file_0042.txt");
        let filter_ms = t1.elapsed().as_millis();
        assert_eq!(tree.matched_files(), 100);
        // 100 dirs + 100 matched files = 200 rows.
        assert_eq!(tree.visible_rows().len(), 200);

        // Even in unoptimized debug builds, 100k operations must stay well bounded.
        assert!(build_ms < 10_000, "100k tree build too slow: {build_ms} ms");
        assert!(
            filter_ms < 5_000,
            "100k tree filter too slow: {filter_ms} ms"
        );
    }
}
