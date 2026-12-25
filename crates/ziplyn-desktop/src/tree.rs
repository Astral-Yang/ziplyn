//! Flat arena-indexed directory tree for high-density virtualized archive browsing.
//!
//! Designed to build, sort, filter, and flatten 100,000+ entries with low memory
//! overhead and zero nested heap maps retained after construction.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use ziplark_core::{ArchiveEntry, MatchMode, Selector};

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

/// One node in the archive hierarchy (index 0 is the synthetic root).
#[derive(Debug, Clone)]
pub struct TreeNode {
    pub name: String,
    pub path: String,
    /// Original entry path stored in the archive metadata (used for core reads/extracts).
    pub raw_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
    pub encrypted: bool,
    pub split: bool,
    pub depth: u16,
    pub children: Vec<u32>,
}

/// Arena-backed archive tree with materialized visible row indices for `Ui::list`.
#[derive(Debug, Clone)]
pub struct ArchiveTree {
    nodes: Vec<TreeNode>,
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
        nodes.push(TreeNode {
            name: String::new(),
            path: String::new(),
            raw_path: String::new(),
            is_dir: true,
            size: 0,
            modified: None,
            encrypted: false,
            split: false,
            depth: 0,
            children: Vec::new(),
        });

        let mut lookup: HashMap<(u32, String), u32> = HashMap::with_capacity(entries.len());
        let mut total_files = 0usize;

        for entry in entries {
            if !entry.is_dir {
                total_files += 1;
            }
            let normalized = entry.path.replace('\\', "/");
            let parts: Vec<&str> = normalized
                .trim_start_matches("./")
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                continue;
            }

            let mut parent_idx = 0u32;
            let mut cur_path = String::new();

            for (depth_idx, part) in parts.iter().enumerate() {
                if !cur_path.is_empty() {
                    cur_path.push('/');
                }
                cur_path.push_str(part);

                let is_last = depth_idx + 1 == parts.len();
                let key = (parent_idx, (*part).to_string());
                let child_idx = if let Some(&existing) = lookup.get(&key) {
                    if is_last {
                        let node = &mut nodes[existing as usize];
                        node.raw_path = entry.path.clone();
                        node.is_dir = entry.is_dir;
                        node.size = entry.size;
                        node.modified = entry.modified;
                        node.encrypted = entry.encrypted;
                        node.split = entry.split;
                    }
                    existing
                } else {
                    let idx = nodes.len() as u32;
                    nodes.push(TreeNode {
                        name: (*part).to_string(),
                        path: cur_path.clone(),
                        raw_path: if is_last {
                            entry.path.clone()
                        } else {
                            cur_path.clone()
                        },
                        is_dir: if is_last { entry.is_dir } else { true },
                        size: if is_last { entry.size } else { 0 },
                        modified: if is_last { entry.modified } else { None },
                        encrypted: if is_last { entry.encrypted } else { false },
                        split: if is_last { entry.split } else { false },
                        depth: depth_idx as u16,
                        children: Vec::new(),
                    });
                    nodes[parent_idx as usize].children.push(idx);
                    lookup.insert(key, idx);
                    idx
                };
                parent_idx = child_idx;
            }
        }

        // Expand top-level directories initially when there are few of them,
        // matching upstream ergonomics while keeping huge flat archives tidy.
        let mut expanded = HashSet::new();
        let top_dirs: Vec<u32> = nodes[0]
            .children
            .iter()
            .copied()
            .filter(|&idx| nodes[idx as usize].is_dir)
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
            if node.is_dir && node.children.iter().any(|&c| nodes[c as usize].is_dir) {
                sidebar_collapsed.insert(idx as u32);
            }
        }

        let mut tree = Self {
            nodes,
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

    pub fn has_child_dirs(&self, idx: u32) -> bool {
        self.nodes
            .get(idx as usize)
            .is_some_and(|n| n.children.iter().any(|&c| self.nodes[c as usize].is_dir))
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
        let mut stack: Vec<u32> = self.nodes[0].children.iter().copied().rev().collect();
        while let Some(idx) = stack.pop() {
            let node = &self.nodes[idx as usize];
            if node.is_dir {
                self.dir_nodes.push(idx);
                if !self.sidebar_collapsed.contains(&idx) {
                    for &child in node.children.iter().rev() {
                        if self.nodes[child as usize].is_dir {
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
        if !self.nodes[idx as usize].is_dir || self.nodes[idx as usize].children.is_empty() {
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
            .map(|&idx| self.nodes[idx as usize].raw_path.clone())
            .collect();
        paths.sort();
        paths
    }

    /// Resolve a normalized or raw entry path back to the archive's original raw path.
    pub fn raw_path_for(&self, candidate: &str) -> String {
        for node in &self.nodes[1..] {
            if node.raw_path == candidate || node.path == candidate {
                return node.raw_path.clone();
            }
        }
        candidate.to_string()
    }

    /// Reveal (expand ancestors, clear scope/filter if hidden) and select a single entry.
    pub fn reveal_and_select(&mut self, candidate: &str) -> Option<String> {
        let mut path = Vec::new();
        if !find_node_path(&self.nodes, 0, candidate, &mut path) {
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
        Some(self.nodes[target_idx as usize].raw_path.clone())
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
        let len = self.nodes.len();
        // Sort each directory's children vector using an immutable snapshot of metadata.
        // We copy only the small child indices per parent and borrow `self.nodes` via raw split
        // by temporarily taking `children`.
        for idx in 0..len {
            if self.nodes[idx].children.len() < 2 {
                continue;
            }
            let mut children = std::mem::take(&mut self.nodes[idx].children);
            children.sort_by(|&a, &b| {
                compare_nodes(&self.nodes[a as usize], &self.nodes[b as usize], col, order)
            });
            self.nodes[idx].children = children;
        }
    }

    fn rebuild_visible(&mut self) {
        self.visible_rows.clear();
        let root_idx = self.scope_dir.unwrap_or(0);
        let trimmed = self.query.trim();
        if trimmed.is_empty() {
            self.matched_files = self.total_files;
            let mut stack: Vec<u32> = self.nodes[root_idx as usize]
                .children
                .iter()
                .copied()
                .rev()
                .collect();
            while let Some(idx) = stack.pop() {
                self.visible_rows.push(idx);
                let node = &self.nodes[idx as usize];
                if node.is_dir && self.expanded.contains(&idx) && !node.children.is_empty() {
                    for &child in node.children.iter().rev() {
                        stack.push(child);
                    }
                }
            }
            return;
        }

        // Case-insensitive Auto selector (`*`/`?` -> glob, else substring).
        let lower_q = trimmed.to_lowercase();
        let selector = Selector::new(&[lower_q], MatchMode::Auto);
        let mut matched_files = 0usize;
        let mut out = Vec::new();
        for &child in &self.nodes[root_idx as usize].children {
            filter_dfs(&self.nodes, child, &selector, &mut out, &mut matched_files);
        }
        self.visible_rows = out;
        self.matched_files = matched_files;
    }
}

fn compare_nodes(a: &TreeNode, b: &TreeNode, col: SortColumn, order: SortOrder) -> Ordering {
    // Directories always come first, regardless of ascending/descending sort.
    if a.is_dir != b.is_dir {
        return if a.is_dir {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let primary = match col {
        SortColumn::Name => cmp_ascii_ci(&a.name, &b.name),
        SortColumn::Size => a.size.cmp(&b.size),
        SortColumn::Modified => a.modified.unwrap_or(0).cmp(&b.modified.unwrap_or(0)),
    };
    let ordered = match order {
        SortOrder::Asc => primary,
        SortOrder::Desc => primary.reverse(),
    };
    if ordered == Ordering::Equal {
        cmp_ascii_ci(&a.name, &b.name)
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
fn find_node_path(nodes: &[TreeNode], idx: u32, candidate: &str, path: &mut Vec<u32>) -> bool {
    path.push(idx);
    if idx != 0 {
        let node = &nodes[idx as usize];
        if node.raw_path == candidate || node.path == candidate {
            return true;
        }
    }
    for &child in &nodes[idx as usize].children {
        if find_node_path(nodes, child, candidate, path) {
            return true;
        }
    }
    path.pop();
    false
}

/// Depth-first filter returning whether `idx` or any descendant matched.
fn filter_dfs(
    nodes: &[TreeNode],
    idx: u32,
    selector: &Selector,
    out: &mut Vec<u32>,
    matched_files: &mut usize,
) -> bool {
    if idx == 0 {
        let mut any = false;
        for &child in &nodes[0].children {
            any |= filter_dfs(nodes, child, selector, out, matched_files);
        }
        return any;
    }

    let node = &nodes[idx as usize];
    let self_matches = selector.matches(&node.path.to_lowercase());
    if !node.is_dir {
        if self_matches {
            *matched_files += 1;
            out.push(idx);
            return true;
        }
        return false;
    }

    let pos = out.len();
    out.push(idx);
    let mut child_matched = false;
    for &child in &node.children {
        child_matched |= filter_dfs(nodes, child, selector, out, matched_files);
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
        assert_eq!(tree.node(tree.visible_rows()[0]).name, "docs");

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
        let paths: Vec<&str> = tree
            .visible_rows()
            .iter()
            .map(|&i| tree.node(i).path.as_str())
            .collect();
        assert_eq!(paths, vec!["docs", "docs/guide.txt"]);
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
