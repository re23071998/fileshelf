use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{
    AppSettings, FolderViewSettings, GroupBy, SavedPane, SavedSplitNode, SortField, SortOrder,
    ViewMode, VirtualLocation,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ActivitySection {
    #[default]
    Explorer,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SidebarMode {
    #[default]
    Expanded,
    Rail,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum StatusBarStyle {
    Classic,
    #[default]
    Floating,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BottomTab {
    #[default]
    Operations,
    Preview,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct PaneId(pub u64);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SplitDirection {
    /// Side-by-side columns (VS Code `Orientation.HORIZONTAL`).
    #[default]
    Horizontal,
    /// Stacked top-to-bottom rows (VS Code `Orientation.VERTICAL`).
    Vertical,
}

/// Orthogonal split tree modeled after rscode's `EditorGrid` / VS Code `gridview.ts`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SplitNode {
    Leaf(PaneId),
    Branch {
        id: u64,
        orientation: SplitDirection,
        children: Vec<SplitNode>,
    },
}

impl SplitNode {
    pub fn collect_panes(&self, out: &mut Vec<PaneId>) {
        match self {
            SplitNode::Leaf(id) => out.push(*id),
            SplitNode::Branch { children, .. } => {
                for child in children {
                    child.collect_panes(out);
                }
            }
        }
    }

    pub fn collect_branch_ids(&self, out: &mut Vec<u64>) {
        if let SplitNode::Branch { id, children, .. } = self {
            out.push(*id);
            for child in children {
                child.collect_branch_ids(out);
            }
        }
    }

    fn contains(&self, target: PaneId) -> bool {
        match self {
            SplitNode::Leaf(id) => *id == target,
            SplitNode::Branch { children, .. } => children.iter().any(|c| c.contains(target)),
        }
    }

    /// Split `reference` along `direction` by inserting `new_pane` right after it:
    /// - If the parent branch already matches `direction`, insert as a sibling right after `reference`.
    /// - Otherwise replace `reference` with a new orthogonal branch `[reference, new_pane]`.
    fn split_leaf(
        &mut self,
        reference: PaneId,
        direction: SplitDirection,
        new_pane: PaneId,
        before: bool,
        alloc_branch_id: &mut impl FnMut() -> u64,
    ) -> bool {
        match self {
            SplitNode::Leaf(id) if *id == reference => {
                let branch_id = alloc_branch_id();
                let children = if before {
                    vec![SplitNode::Leaf(new_pane), SplitNode::Leaf(reference)]
                } else {
                    vec![SplitNode::Leaf(reference), SplitNode::Leaf(new_pane)]
                };
                *self = SplitNode::Branch {
                    id: branch_id,
                    orientation: direction,
                    children,
                };
                true
            }
            SplitNode::Leaf(_) => false,
            SplitNode::Branch {
                orientation,
                children,
                ..
            } => {
                if let Some(pos) = children
                    .iter()
                    .position(|c| matches!(c, SplitNode::Leaf(id) if *id == reference))
                {
                    if *orientation == direction {
                        let at = if before { pos } else { pos + 1 };
                        children.insert(at, SplitNode::Leaf(new_pane));
                    } else {
                        let branch_id = alloc_branch_id();
                        let pair = if before {
                            vec![SplitNode::Leaf(new_pane), SplitNode::Leaf(reference)]
                        } else {
                            vec![SplitNode::Leaf(reference), SplitNode::Leaf(new_pane)]
                        };
                        children[pos] = SplitNode::Branch {
                            id: branch_id,
                            orientation: direction,
                            children: pair,
                        };
                    }
                    return true;
                }
                for child in children.iter_mut() {
                    if child.split_leaf(reference, direction, new_pane, before, alloc_branch_id) {
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Remove `target` from the tree and fold any 1-child branches (and splice same-orientation
    /// nested branches) to preserve strict orthogonality, matching `EditorGrid::remove_group`.
    fn remove_leaf(&mut self, target: PaneId) -> bool {
        let SplitNode::Branch {
            orientation,
            children,
            ..
        } = self
        else {
            return false;
        };

        let removed = if let Some(pos) = children
            .iter()
            .position(|c| matches!(c, SplitNode::Leaf(id) if *id == target))
        {
            children.remove(pos);
            true
        } else {
            let mut found = false;
            for child in children.iter_mut() {
                if child.remove_leaf(target) {
                    found = true;
                    break;
                }
            }
            found
        };

        if !removed {
            return false;
        }

        // Splice any child branch that ended up with the same orientation as this branch.
        let parent_orientation = *orientation;
        let mut i = 0;
        while i < children.len() {
            let same_orientation = matches!(
                &children[i],
                SplitNode::Branch { orientation: child_ori, .. } if *child_ori == parent_orientation
            );
            if same_orientation {
                if let SplitNode::Branch {
                    children: grand_children,
                    ..
                } = children.remove(i)
                {
                    let count = grand_children.len();
                    for (offset, gc) in grand_children.into_iter().enumerate() {
                        children.insert(i + offset, gc);
                    }
                    i += count;
                    continue;
                }
            }
            i += 1;
        }

        // Fold single-child branch into its parent.
        if children.len() == 1 {
            let only = children.pop().unwrap();
            *self = only;
        }

        true
    }
}

#[derive(Clone, Debug)]
pub struct PaneTab {
    id: u64,
    path: PathBuf,
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,
    selected_path: Option<PathBuf>,
    selected_paths: HashSet<PathBuf>,
    anchor_path: Option<PathBuf>,
    focused_path: Option<PathBuf>,
    focus_walk: bool,
    sort_field: SortField,
    sort_order: SortOrder,
    group_by: GroupBy,
    group_order: SortOrder,
    view_mode: ViewMode,
    show_hidden: bool,
    show_dotfiles: bool,
    show_extensions: bool,
    large_icons_size: u32,
    large_icons_spacing: u32,
    icons_size: u32,
    icons_spacing: u32,
    small_icons_spacing: u32,
    /// Temporary tab-scoped view settings used when visiting global-mode folders
    /// until this tab/pane/window is closed (does not overwrite saved global defaults).
    session_global_view: Option<FolderViewSettings>,
    collapsed_groups: HashSet<String>,
    expanded_dirs: HashSet<PathBuf>,
    column_chain: Vec<PathBuf>,
    active_column: usize,
}

impl PaneTab {
    pub fn new(id: u64, path: PathBuf) -> Self {
        Self {
            id,
            path,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            selected_path: None,
            selected_paths: HashSet::new(),
            anchor_path: None,
            focused_path: None,
            focus_walk: false,
            sort_field: SortField::Name,
            sort_order: SortOrder::Asc,
            group_by: GroupBy::None,
            group_order: SortOrder::Asc,
            view_mode: ViewMode::TreeDetails,
            show_hidden: false,
            show_dotfiles: false,
            show_extensions: true,
            large_icons_size: crate::LARGE_ICONS_SIZE_DEFAULT,
            large_icons_spacing: crate::LARGE_ICONS_SPACING_DEFAULT,
            icons_size: crate::ICONS_SIZE_DEFAULT,
            icons_spacing: crate::ICONS_SPACING_DEFAULT,
            small_icons_spacing: crate::SMALL_ICONS_SPACING_DEFAULT,
            session_global_view: None,
            collapsed_groups: HashSet::new(),
            expanded_dirs: HashSet::new(),
            column_chain: Vec::new(),
            active_column: 0,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn title(&self) -> String {
        if let Some(virt) = VirtualLocation::from_path(&self.path) {
            if virt == VirtualLocation::SearchResults {
                if let Some(q) = VirtualLocation::search_query(&self.path) {
                    return format!("Search: {q}");
                }
            }
            return virt.label().to_string();
        }
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.path.to_string_lossy().to_string())
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        VirtualLocation::from_path(&self.path).is_none() && self.path.parent().is_some()
    }

    pub fn selected_path(&self) -> Option<&Path> {
        self.selected_path.as_deref()
    }

    pub fn focused_path(&self) -> Option<&Path> {
        self.focused_path
            .as_deref()
            .or(self.selected_path.as_deref())
    }

    pub fn focus_walk(&self) -> bool {
        self.focus_walk
    }

    /// Move the keyboard focus cursor without changing `selected_paths` (`Ctrl+Arrow`).
    pub fn set_focused_path(&mut self, path: Option<PathBuf>) {
        self.focus_walk = path.is_some();
        self.focused_path = path;
    }

    /// Toggle selection of the currently focused item (`Ctrl+Space`).
    pub fn toggle_focused_selection(&mut self) -> bool {
        let Some(target) = self.focused_path().map(Path::to_path_buf) else {
            return false;
        };
        let was_walk = self.focus_walk;
        self.toggle_select(target);
        self.focus_walk = was_walk;
        true
    }

    pub fn selected_paths(&self) -> &HashSet<PathBuf> {
        &self.selected_paths
    }

    pub fn selected_count(&self) -> usize {
        self.selected_paths.len()
    }

    pub fn set_selected_path(&mut self, path: Option<PathBuf>) {
        self.selected_paths.clear();
        if let Some(p) = &path {
            self.selected_paths.insert(p.clone());
        }
        self.anchor_path = path.clone();
        self.focused_path = path.clone();
        self.focus_walk = false;
        self.selected_path = path;
    }

    pub fn toggle_select(&mut self, path: PathBuf) {
        self.focused_path = Some(path.clone());
        self.focus_walk = false;
        if self.selected_paths.remove(&path) {
            if self.selected_path.as_deref() == Some(path.as_path()) {
                self.selected_path = self.selected_paths.iter().next().cloned();
            }
        } else {
            self.selected_paths.insert(path.clone());
            self.selected_path = Some(path.clone());
            self.anchor_path = Some(path);
        }
    }

    pub fn select_range(&mut self, ordered: &[PathBuf], target: &Path) {
        let Some(target_ix) = ordered.iter().position(|p| p.as_path() == target) else {
            self.set_selected_path(Some(target.to_path_buf()));
            return;
        };
        let anchor_ix = self
            .anchor_path
            .as_deref()
            .or(self.focused_path.as_deref())
            .and_then(|a| ordered.iter().position(|p| p.as_path() == a))
            .unwrap_or(target_ix);
        let (start, end) = if anchor_ix <= target_ix {
            (anchor_ix, target_ix)
        } else {
            (target_ix, anchor_ix)
        };
        self.selected_paths.clear();
        for path in &ordered[start..=end] {
            self.selected_paths.insert(path.clone());
        }
        self.selected_path = Some(target.to_path_buf());
        self.focused_path = Some(target.to_path_buf());
        self.focus_walk = false;
        if self.anchor_path.is_none() {
            self.anchor_path = Some(ordered[anchor_ix].clone());
        }
    }

    pub fn select_all(&mut self, ordered: &[PathBuf]) {
        self.selected_paths.clear();
        for path in ordered {
            self.selected_paths.insert(path.clone());
        }
        self.focus_walk = false;
        if self.selected_path.is_none() {
            self.selected_path = ordered.first().cloned();
            self.anchor_path = self.selected_path.clone();
            self.focused_path = self.selected_path.clone();
        }
    }

    pub fn set_selected_paths(&mut self, paths: HashSet<PathBuf>, primary: Option<PathBuf>) {
        let primary = primary.or_else(|| paths.iter().next().cloned());
        self.selected_paths = paths;
        self.selected_path = primary.clone();
        self.focused_path = primary.clone();
        self.focus_walk = false;
        self.anchor_path = primary;
    }

    pub fn clear_selection(&mut self) {
        self.selected_paths.clear();
        self.selected_path = None;
        self.anchor_path = None;
        self.focused_path = None;
        self.focus_walk = false;
    }

    pub fn sort_field(&self) -> SortField {
        self.sort_field
    }

    pub fn sort_order(&self) -> SortOrder {
        self.sort_order
    }

    pub fn group_by(&self) -> GroupBy {
        self.group_by
    }

    pub fn group_order(&self) -> SortOrder {
        self.group_order
    }

    pub fn view_mode(&self) -> ViewMode {
        self.view_mode
    }

    pub fn set_view_mode(&mut self, mode: ViewMode) {
        self.view_mode = mode;
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        self.show_hidden = show_hidden;
    }

    pub fn show_dotfiles(&self) -> bool {
        self.show_dotfiles
    }

    pub fn set_show_dotfiles(&mut self, show_dotfiles: bool) {
        self.show_dotfiles = show_dotfiles;
    }

    pub fn show_extensions(&self) -> bool {
        self.show_extensions
    }

    pub fn set_show_extensions(&mut self, show_extensions: bool) {
        self.show_extensions = show_extensions;
    }

    pub fn view_settings(&self) -> FolderViewSettings {
        FolderViewSettings {
            view_mode: self.view_mode,
            sort_field: self.sort_field,
            sort_order: self.sort_order,
            group_by: self.group_by,
            group_order: self.group_order,
            show_hidden: self.show_hidden,
            show_dotfiles: self.show_dotfiles,
            show_extensions: self.show_extensions,
            large_icons_size: self.large_icons_size,
            large_icons_spacing: self.large_icons_spacing,
            icons_size: self.icons_size,
            icons_spacing: self.icons_spacing,
            small_icons_spacing: self.small_icons_spacing,
        }
    }

    pub fn apply_view_settings(&mut self, settings: FolderViewSettings) {
        self.view_mode = settings.view_mode;
        self.sort_field = settings.sort_field;
        self.sort_order = settings.sort_order;
        if self.group_by != settings.group_by {
            self.group_by = settings.group_by;
            self.collapsed_groups.clear();
        }
        self.group_order = settings.group_order;
        self.show_hidden = settings.show_hidden;
        self.show_dotfiles = settings.show_dotfiles;
        self.show_extensions = settings.show_extensions;
        self.large_icons_size = settings.large_icons_size;
        self.large_icons_spacing = settings.large_icons_spacing;
        self.icons_size = settings.icons_size;
        self.icons_spacing = settings.icons_spacing;
        self.small_icons_spacing = settings.small_icons_spacing;
    }

    pub fn session_global_view(&self) -> Option<FolderViewSettings> {
        self.session_global_view
    }

    pub fn set_session_global_view(&mut self, settings: Option<FolderViewSettings>) {
        self.session_global_view = settings;
    }

    pub fn collapsed_groups(&self) -> &HashSet<String> {
        &self.collapsed_groups
    }

    pub fn expanded_dirs(&self) -> &HashSet<PathBuf> {
        &self.expanded_dirs
    }

    pub fn toggle_expanded_dir(&mut self, dir: PathBuf) -> bool {
        if self.expanded_dirs.remove(&dir) {
            false
        } else {
            self.expanded_dirs.insert(dir);
            true
        }
    }

    pub fn expand_dir(&mut self, dir: PathBuf) {
        self.expanded_dirs.insert(dir);
    }

    pub fn collapse_dir(&mut self, dir: &Path) {
        self.expanded_dirs.remove(dir);
    }

    pub fn collapse_dir_subtree(&mut self, dir: &Path) {
        self.expanded_dirs
            .retain(|p| p != dir && !p.starts_with(dir));
    }

    pub fn column_chain(&self) -> &[PathBuf] {
        &self.column_chain
    }

    pub fn active_column(&self) -> usize {
        self.active_column.min(self.column_chain.len())
    }

    pub fn set_active_column(&mut self, column_index: usize) {
        self.active_column = column_index.min(self.column_chain.len());
    }

    pub fn set_column_selection(&mut self, column_index: usize, dir: Option<PathBuf>) {
        self.column_chain.truncate(column_index);
        if let Some(sub) = dir {
            self.column_chain.push(sub);
        }
        self.active_column = column_index.min(self.column_chain.len());
    }

    pub fn restore_open_subdirs(&mut self, expanded_dirs: Vec<PathBuf>, column_chain: Vec<PathBuf>) {
        self.expanded_dirs = expanded_dirs.into_iter().collect();
        self.active_column = column_chain.len().saturating_sub(1);
        self.column_chain = column_chain;
    }

    pub fn prune_subdir(&mut self, dir: &Path) {
        self.expanded_dirs.remove(dir);
        if let Some(ix) = self.column_chain.iter().position(|p| p == dir) {
            self.column_chain.truncate(ix);
            self.active_column = self.active_column.min(self.column_chain.len());
        }
    }

    pub fn set_sort_field(&mut self, field: SortField) {
        self.sort_field = field;
    }

    pub fn set_sort_order(&mut self, order: SortOrder) {
        self.sort_order = order;
    }

    pub fn set_group_by(&mut self, group_by: GroupBy) {
        if self.group_by != group_by {
            self.group_by = group_by;
            self.collapsed_groups.clear();
        }
    }

    pub fn toggle_group_collapsed(&mut self, key: &str) {
        if !self.collapsed_groups.remove(key) {
            self.collapsed_groups.insert(key.to_string());
        }
    }

    pub fn toggle_sort(&mut self, field: SortField) {
        if self.sort_field == field {
            self.sort_order = self.sort_order.toggled();
        } else {
            self.sort_field = field;
            self.sort_order = SortOrder::Asc;
        }
    }

    pub fn navigate(&mut self, target: PathBuf) -> bool {
        if self.path == target {
            return false;
        }
        let previous = std::mem::replace(&mut self.path, target);
        self.back_stack.push(previous);
        self.forward_stack.clear();
        self.clear_selection();
        self.anchor_path = None;
        self.focused_path = None;
        self.expanded_dirs.clear();
        self.column_chain.clear();
        self.active_column = 0;
        true
    }

    pub fn go_back(&mut self) -> bool {
        let Some(previous) = self.back_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.path, previous);
        self.forward_stack.push(current);
        self.clear_selection();
        self.anchor_path = None;
        self.focused_path = None;
        self.expanded_dirs.clear();
        self.column_chain.clear();
        self.active_column = 0;
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.path, next);
        self.back_stack.push(current);
        self.clear_selection();
        self.anchor_path = None;
        self.focused_path = None;
        self.expanded_dirs.clear();
        self.column_chain.clear();
        self.active_column = 0;
        true
    }

    pub fn go_up(&mut self) -> bool {
        let Some(parent) = self.path.parent().map(Path::to_path_buf) else {
            return false;
        };
        self.navigate(parent)
    }
}

#[derive(Clone, Debug)]
pub struct PaneState {
    id: PaneId,
    tabs: Vec<PaneTab>,
    active_tab_index: usize,
}

impl PaneState {
    pub fn new(id: PaneId, initial_tab: PaneTab) -> Self {
        Self {
            id,
            tabs: vec![initial_tab],
            active_tab_index: 0,
        }
    }

    pub fn id(&self) -> PaneId {
        self.id
    }

    pub fn tabs(&self) -> &[PaneTab] {
        &self.tabs
    }

    pub fn tabs_mut(&mut self) -> &mut [PaneTab] {
        &mut self.tabs
    }

    pub fn active_tab_index(&self) -> usize {
        self.active_tab_index
    }

    pub fn active_tab(&self) -> &PaneTab {
        &self.tabs[self.active_tab_index]
    }

    pub fn active_tab_mut(&mut self) -> &mut PaneTab {
        &mut self.tabs[self.active_tab_index]
    }

    pub fn select_tab(&mut self, index: usize) -> bool {
        if index < self.tabs.len() && index != self.active_tab_index {
            self.active_tab_index = index;
            true
        } else {
            false
        }
    }

    pub fn open_tab(&mut self, tab: PaneTab) {
        self.tabs.push(tab);
        self.active_tab_index = self.tabs.len() - 1;
    }

    /// Append a tab without switching `active_tab_index` away from the current tab.
    pub fn open_tab_in_background(&mut self, tab: PaneTab) {
        self.tabs.push(tab);
    }

    pub fn insert_tab(&mut self, index: usize, tab: PaneTab) {
        let idx = index.min(self.tabs.len());
        self.tabs.insert(idx, tab);
        self.active_tab_index = idx;
    }

    pub fn reorder_tab(&mut self, from_index: usize, to_index: usize) -> bool {
        if from_index >= self.tabs.len() || to_index >= self.tabs.len() || from_index == to_index {
            return false;
        }
        let active_id = self.tabs[self.active_tab_index].id();
        let tab = self.tabs.remove(from_index);
        self.tabs.insert(to_index, tab);
        if let Some(new_active) = self.tabs.iter().position(|t| t.id() == active_id) {
            self.active_tab_index = new_active;
        }
        true
    }

    pub fn take_tab_by_id(&mut self, tab_id: u64) -> Option<PaneTab> {
        let idx = self.tabs.iter().position(|t| t.id() == tab_id)?;
        let tab = self.tabs.remove(idx);
        if !self.tabs.is_empty() {
            if self.active_tab_index >= self.tabs.len() {
                self.active_tab_index = self.tabs.len() - 1;
            } else if idx < self.active_tab_index {
                self.active_tab_index -= 1;
            }
        }
        Some(tab)
    }

    pub fn close_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return false;
        }
        self.tabs.remove(index);
        if self.active_tab_index >= self.tabs.len() {
            self.active_tab_index = self.tabs.len() - 1;
        } else if index < self.active_tab_index {
            self.active_tab_index -= 1;
        }
        true
    }

    /// Close every tab in this pane except `keep_index`. Returns `(any_closed, active_changed)`.
    pub fn close_other_tabs(&mut self, keep_index: usize) -> (bool, bool) {
        if self.tabs.len() <= 1 || keep_index >= self.tabs.len() {
            return (false, false);
        }
        let active_changed = self.active_tab_index != keep_index;
        let kept = self.tabs.remove(keep_index);
        self.tabs.clear();
        self.tabs.push(kept);
        self.active_tab_index = 0;
        (true, active_changed)
    }

    /// Close all tabs strictly to the right of `index`. Returns `(any_closed, active_changed)`.
    pub fn close_tabs_to_right(&mut self, index: usize) -> (bool, bool) {
        if index + 1 >= self.tabs.len() {
            return (false, false);
        }
        let active_changed = self.active_tab_index > index;
        self.tabs.truncate(index + 1);
        if active_changed {
            self.active_tab_index = index;
        }
        (true, active_changed)
    }

    /// Close all tabs strictly to the left of `index`. Returns `(any_closed, active_changed)`.
    pub fn close_tabs_to_left(&mut self, index: usize) -> (bool, bool) {
        if index == 0 || index >= self.tabs.len() {
            return (false, false);
        }
        let active_changed = self.active_tab_index < index;
        self.tabs.drain(..index);
        if active_changed {
            self.active_tab_index = 0;
        } else {
            self.active_tab_index -= index;
        }
        (true, active_changed)
    }
}

#[derive(Clone, Debug)]
pub struct WorkspaceState {
    next_tab_id: u64,
    next_pane_id: u64,
    next_branch_id: u64,
    root: SplitNode,
    panes: HashMap<PaneId, PaneState>,
    active_pane: PaneId,
    /// Left Explorer sidebar state (`Expanded`, `Rail`, or `Hidden`).
    sidebar_mode: SidebarMode,
    right_panel_visible: bool,
    tab_bar_visible: bool,
    path_bar_visible: bool,
    status_bar_visible: bool,
    status_bar_style: StatusBarStyle,
    bottom_panel_visible: bool,
    bottom_tab: BottomTab,
    explorer_show_home: bool,
    explorer_show_favorites: bool,
    explorer_show_recent: bool,
    explorer_show_frequent: bool,
    explorer_show_recycle_bin: bool,
    explorer_show_quick_access: bool,
    explorer_show_this_pc: bool,
    explorer_quick_access_expanded: bool,
    explorer_this_pc_expanded: bool,
}

impl WorkspaceState {
    pub fn new(initial_path: PathBuf) -> Self {
        let initial_pane_id = PaneId(1);
        let initial_tab = PaneTab::new(1, initial_path);
        let mut panes = HashMap::new();
        panes.insert(initial_pane_id, PaneState::new(initial_pane_id, initial_tab));

        Self {
            next_tab_id: 2,
            next_pane_id: 2,
            next_branch_id: 1,
            root: SplitNode::Leaf(initial_pane_id),
            panes,
            active_pane: initial_pane_id,
            sidebar_mode: SidebarMode::Expanded,
            right_panel_visible: false,
            tab_bar_visible: true,
            path_bar_visible: true,
            status_bar_visible: true,
            status_bar_style: StatusBarStyle::Floating,
            bottom_panel_visible: false,
            bottom_tab: BottomTab::Operations,
            explorer_show_home: true,
            explorer_show_favorites: true,
            explorer_show_recent: true,
            explorer_show_frequent: true,
            explorer_show_recycle_bin: false,
            explorer_show_quick_access: true,
            explorer_show_this_pc: true,
            explorer_quick_access_expanded: true,
            explorer_this_pc_expanded: true,
        }
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn alloc_pane_id(&mut self) -> PaneId {
        let id = PaneId(self.next_pane_id);
        self.next_pane_id += 1;
        id
    }

    pub fn split_root(&self) -> &SplitNode {
        &self.root
    }

    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::with_capacity(self.panes.len());
        self.root.collect_panes(&mut out);
        out
    }

    pub fn branch_ids(&self) -> Vec<u64> {
        let mut out = Vec::new();
        self.root.collect_branch_ids(&mut out);
        out
    }

    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    pub fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    pub fn active_pane_id(&self) -> PaneId {
        self.active_pane
    }

    /// Apply persisted panel visibility and sidebar section preferences.
    pub fn apply_panel_settings(&mut self, settings: &AppSettings) {
        self.sidebar_mode = settings.sidebar_mode;
        self.right_panel_visible = settings.right_panel_visible;
        self.tab_bar_visible = settings.tab_bar_visible;
        self.path_bar_visible = settings.path_bar_visible;
        self.status_bar_visible = settings.status_bar_visible;
        self.status_bar_style = settings.status_bar_style;
        self.explorer_show_home = settings.explorer_show_home;
        self.explorer_show_favorites = settings.explorer_show_favorites;
        self.explorer_show_recent = settings.explorer_show_recent;
        self.explorer_show_frequent = settings.explorer_show_frequent;
        self.explorer_show_recycle_bin = settings.explorer_show_recycle_bin;
        self.explorer_show_quick_access = settings.explorer_show_quick_access;
        self.explorer_show_this_pc = settings.explorer_show_this_pc;
        self.explorer_quick_access_expanded = settings.explorer_quick_access_expanded;
        self.explorer_this_pc_expanded = settings.explorer_this_pc_expanded;
    }

    /// Copy panel visibility and sidebar section preferences into `settings`.
    pub fn copy_panel_settings_to(&self, settings: &mut AppSettings) {
        settings.sidebar_mode = self.sidebar_mode;
        settings.right_panel_visible = self.right_panel_visible;
        settings.tab_bar_visible = self.tab_bar_visible;
        settings.path_bar_visible = self.path_bar_visible;
        settings.status_bar_visible = self.status_bar_visible;
        settings.status_bar_style = self.status_bar_style;
        settings.explorer_show_home = self.explorer_show_home;
        settings.explorer_show_favorites = self.explorer_show_favorites;
        settings.explorer_show_recent = self.explorer_show_recent;
        settings.explorer_show_frequent = self.explorer_show_frequent;
        settings.explorer_show_recycle_bin = self.explorer_show_recycle_bin;
        settings.explorer_show_quick_access = self.explorer_show_quick_access;
        settings.explorer_show_this_pc = self.explorer_show_this_pc;
        settings.explorer_quick_access_expanded = self.explorer_quick_access_expanded;
        settings.explorer_this_pc_expanded = self.explorer_this_pc_expanded;
    }

    /// Export the recursive split tree and the 0-based active pane leaf index for session persistence.
    pub fn export_split_snapshot(&self) -> (SavedSplitNode, usize) {
        fn build(node: &SplitNode, panes: &HashMap<PaneId, PaneState>) -> SavedSplitNode {
            match node {
                SplitNode::Leaf(id) => {
                    let saved = panes
                        .get(id)
                        .map(|pane| {
                            let tab_views: Vec<Option<FolderViewSettings>> = pane
                                .tabs()
                                .iter()
                                .map(|t| t.session_global_view())
                                .collect();
                            let tab_views = if tab_views.iter().any(Option::is_some) {
                                tab_views
                            } else {
                                Vec::new()
                            };
                            let tab_expanded_dirs: Vec<Vec<PathBuf>> = pane
                                .tabs()
                                .iter()
                                .map(|t| {
                                    let mut dirs: Vec<PathBuf> =
                                        t.expanded_dirs().iter().cloned().collect();
                                    dirs.sort();
                                    dirs
                                })
                                .collect();
                            let tab_expanded_dirs = if tab_expanded_dirs.iter().any(|v| !v.is_empty()) {
                                tab_expanded_dirs
                            } else {
                                Vec::new()
                            };
                            let tab_column_chains: Vec<Vec<PathBuf>> = pane
                                .tabs()
                                .iter()
                                .map(|t| t.column_chain().to_vec())
                                .collect();
                            let tab_column_chains = if tab_column_chains.iter().any(|v| !v.is_empty()) {
                                tab_column_chains
                            } else {
                                Vec::new()
                            };
                            SavedPane {
                                tabs: pane.tabs().iter().map(|t| t.path().to_path_buf()).collect(),
                                active_tab_index: pane.active_tab_index(),
                                tab_views,
                                tab_expanded_dirs,
                                tab_column_chains,
                            }
                        })
                        .unwrap_or(SavedPane {
                            tabs: Vec::new(),
                            active_tab_index: 0,
                            tab_views: Vec::new(),
                            tab_expanded_dirs: Vec::new(),
                            tab_column_chains: Vec::new(),
                        });
                    SavedSplitNode::Leaf(saved)
                }
                SplitNode::Branch {
                    orientation,
                    children,
                    ..
                } => SavedSplitNode::Branch {
                    orientation: *orientation,
                    children: children.iter().map(|c| build(c, panes)).collect(),
                },
            }
        }

        let pane_order = self.pane_ids();
        let active_idx = pane_order
            .iter()
            .position(|id| *id == self.active_pane)
            .unwrap_or(0);
        (build(&self.root, &self.panes), active_idx)
    }

    /// Reconstruct a `WorkspaceState` from a persisted split tree snapshot.
    pub fn from_saved_split(
        saved_root: SavedSplitNode,
        active_pane_index: usize,
        fallback_dir: PathBuf,
    ) -> Self {
        let mut next_tab_id = 1u64;
        let mut next_pane_id = 1u64;
        let mut next_branch_id = 1u64;
        let mut panes = HashMap::new();
        let mut leaf_order = Vec::new();

        fn rebuild(
            node: SavedSplitNode,
            fallback_dir: &Path,
            next_tab_id: &mut u64,
            next_pane_id: &mut u64,
            next_branch_id: &mut u64,
            panes: &mut HashMap<PaneId, PaneState>,
            leaf_order: &mut Vec<PaneId>,
        ) -> Option<SplitNode> {
            match node {
                SavedSplitNode::Leaf(saved_pane) => {
                    let pane_id = PaneId(*next_pane_id);
                    *next_pane_id += 1;

                    let paths: Vec<PathBuf> = if saved_pane.tabs.is_empty() {
                        vec![fallback_dir.to_path_buf()]
                    } else {
                        saved_pane
                            .tabs
                            .into_iter()
                            .map(|p| {
                                if VirtualLocation::from_path(&p) == Some(VirtualLocation::Home) {
                                    fallback_dir.to_path_buf()
                                } else {
                                    p
                                }
                            })
                            .collect()
                    };
                    let mut views_iter = saved_pane.tab_views.into_iter();
                    let mut expanded_iter = saved_pane.tab_expanded_dirs.into_iter();
                    let mut chains_iter = saved_pane.tab_column_chains.into_iter();
                    let apply_saved_tab_state = |tab: &mut PaneTab,
                                                 view: Option<FolderViewSettings>,
                                                 expanded: Vec<PathBuf>,
                                                 chain: Vec<PathBuf>| {
                        if let Some(mut v) = view {
                            v.clamp_in_place();
                            tab.set_session_global_view(Some(v));
                            tab.apply_view_settings(v);
                        }
                        if !expanded.is_empty() || !chain.is_empty() {
                            tab.restore_open_subdirs(expanded, chain);
                        }
                    };

                    let mut iter = paths.into_iter();
                    let first_path = iter.next().unwrap_or_else(|| fallback_dir.to_path_buf());
                    let mut first_tab = PaneTab::new(*next_tab_id, first_path);
                    apply_saved_tab_state(
                        &mut first_tab,
                        views_iter.next().flatten(),
                        expanded_iter.next().unwrap_or_default(),
                        chains_iter.next().unwrap_or_default(),
                    );
                    *next_tab_id += 1;

                    let mut pane = PaneState::new(pane_id, first_tab);
                    for path in iter {
                        let mut tab = PaneTab::new(*next_tab_id, path);
                        apply_saved_tab_state(
                            &mut tab,
                            views_iter.next().flatten(),
                            expanded_iter.next().unwrap_or_default(),
                            chains_iter.next().unwrap_or_default(),
                        );
                        *next_tab_id += 1;
                        pane.open_tab_in_background(tab);
                    }
                    let target_idx = saved_pane
                        .active_tab_index
                        .min(pane.tabs().len().saturating_sub(1));
                    pane.select_tab(target_idx);

                    panes.insert(pane_id, pane);
                    leaf_order.push(pane_id);
                    Some(SplitNode::Leaf(pane_id))
                }
                SavedSplitNode::Branch {
                    orientation,
                    children,
                } => {
                    let mut built = Vec::with_capacity(children.len());
                    for child in children {
                        if let Some(c) = rebuild(
                            child,
                            fallback_dir,
                            next_tab_id,
                            next_pane_id,
                            next_branch_id,
                            panes,
                            leaf_order,
                        ) {
                            built.push(c);
                        }
                    }
                    match built.len() {
                        0 => None,
                        1 => Some(built.pop().unwrap()),
                        _ => {
                            let id = *next_branch_id;
                            *next_branch_id += 1;
                            Some(SplitNode::Branch {
                                id,
                                orientation,
                                children: built,
                            })
                        }
                    }
                }
            }
        }

        let root = rebuild(
            saved_root,
            &fallback_dir,
            &mut next_tab_id,
            &mut next_pane_id,
            &mut next_branch_id,
            &mut panes,
            &mut leaf_order,
        );

        let Some(root) = root else {
            return Self::new(fallback_dir);
        };
        let active_pane = leaf_order
            .get(active_pane_index)
            .copied()
            .or_else(|| leaf_order.first().copied())
            .unwrap_or(PaneId(1));

        let mut ws = Self::new(fallback_dir);
        ws.next_tab_id = next_tab_id;
        ws.next_pane_id = next_pane_id;
        ws.next_branch_id = next_branch_id;
        ws.root = root;
        ws.panes = panes;
        ws.active_pane = active_pane;
        ws
    }

    pub fn set_active_pane(&mut self, pane: PaneId) {
        if self.panes.contains_key(&pane) {
            self.active_pane = pane;
        }
    }

    pub fn pane(&self, pane: PaneId) -> Option<&PaneState> {
        self.panes.get(&pane)
    }

    pub fn pane_mut(&mut self, pane: PaneId) -> Option<&mut PaneState> {
        self.panes.get_mut(&pane)
    }

    pub fn active_pane(&self) -> &PaneState {
        self.panes
            .get(&self.active_pane)
            .expect("active pane always exists")
    }

    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        self.panes
            .get_mut(&self.active_pane)
            .expect("active pane always exists")
    }

    pub fn open_new_tab(&mut self, pane: PaneId, path: PathBuf) {
        let id = self.alloc_tab_id();
        if let Some(target) = self.panes.get_mut(&pane) {
            target.open_tab(PaneTab::new(id, path));
            self.active_pane = pane;
        }
    }

    /// Open a new tab in `pane` without switching to it or changing `active_pane`.
    pub fn open_new_tab_in_background(&mut self, pane: PaneId, path: PathBuf) {
        let id = self.alloc_tab_id();
        if let Some(target) = self.panes.get_mut(&pane) {
            target.open_tab_in_background(PaneTab::new(id, path));
        }
    }

    /// Reorder a tab within `pane` from `from_index` to `to_index`.
    pub fn reorder_tab(&mut self, pane: PaneId, from_index: usize, to_index: usize) -> bool {
        self.panes
            .get_mut(&pane)
            .is_some_and(|p| p.reorder_tab(from_index, to_index))
    }

    /// Move `tab_id` from `from_pane` to `to_pane` (at `to_index` or end).
    /// If `from_pane` becomes empty and is in a split layout, closes `from_pane`.
    pub fn move_tab_to_pane(
        &mut self,
        from_pane: PaneId,
        tab_id: u64,
        to_pane: PaneId,
        to_index: Option<usize>,
    ) -> bool {
        if !self.panes.contains_key(&to_pane) {
            return false;
        }
        if from_pane == to_pane {
            let Some(pane) = self.panes.get_mut(&from_pane) else {
                return false;
            };
            let Some(from_ix) = pane.tabs().iter().position(|t| t.id() == tab_id) else {
                return false;
            };
            let target_ix = to_index
                .unwrap_or_else(|| pane.tabs().len().saturating_sub(1))
                .min(pane.tabs().len().saturating_sub(1));
            return pane.reorder_tab(from_ix, target_ix);
        }

        let tab = {
            let Some(src) = self.panes.get_mut(&from_pane) else {
                return false;
            };
            let Some(tab) = src.take_tab_by_id(tab_id) else {
                return false;
            };
            tab
        };

        let src_empty = self
            .panes
            .get(&from_pane)
            .is_some_and(|p| p.tabs().is_empty());
        if src_empty {
            self.close_pane(from_pane);
        }

        if let Some(dst) = self.panes.get_mut(&to_pane) {
            let idx = to_index.unwrap_or_else(|| dst.tabs().len());
            dst.insert_tab(idx, tab);
            self.active_pane = to_pane;
            true
        } else {
            false
        }
    }

    /// Extract `tab_id` from `pane_id` for tearing off into a new window.
    /// Returns `None` if it is the only tab in the only pane of the workspace.
    pub fn extract_tab(&mut self, pane_id: PaneId, tab_id: u64) -> Option<PaneTab> {
        let total_tabs: usize = self.panes.values().map(|p| p.tabs().len()).sum();
        if total_tabs <= 1 {
            return None;
        }
        let tab = self.panes.get_mut(&pane_id)?.take_tab_by_id(tab_id)?;
        let empty = self
            .panes
            .get(&pane_id)
            .is_some_and(|p| p.tabs().is_empty());
        if empty {
            self.close_pane(pane_id);
        }
        Some(tab)
    }

    /// Split `reference` pane in `direction`, opening a new pane at the same path and focusing it.
    pub fn split_pane(&mut self, reference: PaneId, direction: SplitDirection) -> Option<PaneId> {
        let path = self.panes.get(&reference)?.active_tab().path().to_path_buf();
        self.split_pane_at(reference, direction, false, path)
    }

    /// Split `reference` pane in `direction` (`before = true` places the new pane left/above),
    /// opening `initial_path` and focusing the new pane.
    pub fn split_pane_at(
        &mut self,
        reference: PaneId,
        direction: SplitDirection,
        before: bool,
        initial_path: PathBuf,
    ) -> Option<PaneId> {
        let new_pane = self.split_pane_at_background(reference, direction, before, initial_path)?;
        self.active_pane = new_pane;
        Some(new_pane)
    }

    /// Split `reference` pane in `direction` without changing `active_pane`.
    pub fn split_pane_at_background(
        &mut self,
        reference: PaneId,
        direction: SplitDirection,
        before: bool,
        initial_path: PathBuf,
    ) -> Option<PaneId> {
        if !self.root.contains(reference) {
            return None;
        }
        let new_pane = self.alloc_pane_id();
        let tab_id = self.alloc_tab_id();
        let mut next_branch = self.next_branch_id;
        let inserted =
            self.root
                .split_leaf(reference, direction, new_pane, before, &mut || {
                    let id = next_branch;
                    next_branch += 1;
                    id
                });
        if !inserted {
            return None;
        }
        self.next_branch_id = next_branch;
        self.panes.insert(
            new_pane,
            PaneState::new(new_pane, PaneTab::new(tab_id, initial_path)),
        );
        Some(new_pane)
    }

    /// Remove `pane_id` from the split tree (if more than one pane exists) and focus a neighbor.
    pub fn close_pane(&mut self, pane_id: PaneId) -> bool {
        if self.panes.len() <= 1 || !self.panes.contains_key(&pane_id) {
            return false;
        }
        let order_before = self.pane_ids();
        let old_pos = order_before
            .iter()
            .position(|&id| id == pane_id)
            .unwrap_or(0);

        if !self.root.remove_leaf(pane_id) {
            return false;
        }
        self.panes.remove(&pane_id);

        if self.active_pane == pane_id {
            let remaining = self.pane_ids();
            let next_ix = old_pos.saturating_sub(1).min(remaining.len() - 1);
            self.active_pane = remaining[next_ix];
        }
        true
    }

    /// Close every pane except `keep_pane`, folding the split tree back to a single leaf.
    /// Returns the IDs of all removed panes.
    pub fn close_other_panes(&mut self, keep_pane: PaneId) -> Vec<PaneId> {
        if self.panes.len() <= 1 || !self.panes.contains_key(&keep_pane) {
            return Vec::new();
        }
        let removed: Vec<PaneId> = self
            .pane_ids()
            .into_iter()
            .filter(|&id| id != keep_pane)
            .collect();
        self.panes.retain(|&id, _| id == keep_pane);
        self.root = SplitNode::Leaf(keep_pane);
        self.active_pane = keep_pane;
        removed
    }

    /// Close a tab in `pane_id`. If it is the last tab of a split pane, closes the pane instead
    /// (matching VS Code / rscode behavior). Returns `(tab_closed, pane_closed)`.
    pub fn close_tab_or_pane(&mut self, pane_id: PaneId, tab_index: usize) -> (bool, bool) {
        let tab_count = self.panes.get(&pane_id).map(|p| p.tabs().len()).unwrap_or(0);
        if tab_count > 1 {
            let closed = self
                .panes
                .get_mut(&pane_id)
                .map(|p| p.close_tab(tab_index))
                .unwrap_or(false);
            (closed, false)
        } else if self.panes.len() > 1 {
            let closed_pane = self.close_pane(pane_id);
            (false, closed_pane)
        } else {
            (false, false)
        }
    }

    /// Close all tabs in `pane_id` except `keep_index`. Returns `(any_closed, active_changed)`.
    pub fn close_other_tabs(&mut self, pane_id: PaneId, keep_index: usize) -> (bool, bool) {
        self.panes
            .get_mut(&pane_id)
            .map(|p| p.close_other_tabs(keep_index))
            .unwrap_or((false, false))
    }

    /// Close all tabs strictly to the right of `index` in `pane_id`.
    /// Returns `(any_closed, active_changed)`.
    pub fn close_tabs_to_right(&mut self, pane_id: PaneId, index: usize) -> (bool, bool) {
        self.panes
            .get_mut(&pane_id)
            .map(|p| p.close_tabs_to_right(index))
            .unwrap_or((false, false))
    }

    /// Close all tabs strictly to the left of `index` in `pane_id`.
    /// Returns `(any_closed, active_changed)`.
    pub fn close_tabs_to_left(&mut self, pane_id: PaneId, index: usize) -> (bool, bool) {
        self.panes
            .get_mut(&pane_id)
            .map(|p| p.close_tabs_to_left(index))
            .unwrap_or((false, false))
    }

    pub fn sidebar_mode(&self) -> SidebarMode {
        self.sidebar_mode
    }

    /// Whether the left Explorer panel is expanded (`true`) vs. collapsed/hidden (`false`).
    pub fn sidebar_expanded(&self) -> bool {
        self.sidebar_mode == SidebarMode::Expanded
    }

    pub fn sidebar_hidden(&self) -> bool {
        self.sidebar_mode == SidebarMode::Hidden
    }

    pub fn set_sidebar_expanded(&mut self, expanded: bool) {
        self.sidebar_mode = if expanded {
            SidebarMode::Expanded
        } else {
            SidebarMode::Rail
        };
    }

    pub fn hide_sidebar(&mut self) {
        self.sidebar_mode = SidebarMode::Hidden;
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_mode = match self.sidebar_mode {
            SidebarMode::Expanded => SidebarMode::Rail,
            SidebarMode::Rail | SidebarMode::Hidden => SidebarMode::Expanded,
        };
    }

    pub fn explorer_show_home(&self) -> bool {
        self.explorer_show_home
    }

    pub fn toggle_explorer_home(&mut self) {
        self.explorer_show_home = !self.explorer_show_home;
    }

    pub fn explorer_show_favorites(&self) -> bool {
        self.explorer_show_favorites
    }

    pub fn toggle_explorer_favorites(&mut self) {
        self.explorer_show_favorites = !self.explorer_show_favorites;
    }

    pub fn explorer_show_recent(&self) -> bool {
        self.explorer_show_recent
    }

    pub fn toggle_explorer_recent(&mut self) {
        self.explorer_show_recent = !self.explorer_show_recent;
    }

    pub fn explorer_show_frequent(&self) -> bool {
        self.explorer_show_frequent
    }

    pub fn toggle_explorer_frequent(&mut self) {
        self.explorer_show_frequent = !self.explorer_show_frequent;
    }

    pub fn explorer_show_recycle_bin(&self) -> bool {
        self.explorer_show_recycle_bin
    }

    pub fn toggle_explorer_recycle_bin(&mut self) {
        self.explorer_show_recycle_bin = !self.explorer_show_recycle_bin;
    }

    pub fn explorer_show_quick_access(&self) -> bool {
        self.explorer_show_quick_access
    }

    pub fn toggle_explorer_quick_access(&mut self) {
        self.explorer_show_quick_access = !self.explorer_show_quick_access;
    }

    pub fn explorer_show_this_pc(&self) -> bool {
        self.explorer_show_this_pc
    }

    pub fn toggle_explorer_this_pc(&mut self) {
        self.explorer_show_this_pc = !self.explorer_show_this_pc;
    }

    pub fn explorer_quick_access_expanded(&self) -> bool {
        self.explorer_quick_access_expanded
    }

    pub fn toggle_explorer_quick_access_expanded(&mut self) {
        self.explorer_quick_access_expanded = !self.explorer_quick_access_expanded;
    }

    pub fn explorer_this_pc_expanded(&self) -> bool {
        self.explorer_this_pc_expanded
    }

    pub fn toggle_explorer_this_pc_expanded(&mut self) {
        self.explorer_this_pc_expanded = !self.explorer_this_pc_expanded;
    }

    pub fn right_panel_visible(&self) -> bool {
        self.right_panel_visible
    }

    pub fn toggle_right_panel(&mut self) {
        self.right_panel_visible = !self.right_panel_visible;
    }

    pub fn status_bar_visible(&self) -> bool {
        self.status_bar_visible
    }

    pub fn toggle_status_bar(&mut self) {
        self.status_bar_visible = !self.status_bar_visible;
    }

    pub fn status_bar_style(&self) -> StatusBarStyle {
        self.status_bar_style
    }

    pub fn set_status_bar_style(&mut self, style: StatusBarStyle) {
        self.status_bar_style = style;
    }

    pub fn tab_bar_visible(&self) -> bool {
        self.tab_bar_visible
    }

    pub fn toggle_tab_bar(&mut self) {
        self.tab_bar_visible = !self.tab_bar_visible;
    }

    pub fn path_bar_visible(&self) -> bool {
        self.path_bar_visible
    }

    pub fn toggle_path_bar(&mut self) {
        self.path_bar_visible = !self.path_bar_visible;
    }

    pub fn bottom_panel_visible(&self) -> bool {
        self.bottom_panel_visible
    }

    pub fn toggle_bottom_panel(&mut self) {
        self.bottom_panel_visible = !self.bottom_panel_visible;
    }

    pub fn bottom_tab(&self) -> BottomTab {
        self.bottom_tab
    }

    pub fn set_bottom_tab(&mut self, tab: BottomTab) {
        self.bottom_tab = tab;
        self.bottom_panel_visible = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_history_tracks_back_forward_and_up() {
        let mut tab = PaneTab::new(1, PathBuf::from(r"C:\Users"));
        assert!(tab.navigate(PathBuf::from(r"C:\Users\re")));
        assert!(tab.can_go_back());
        assert!(!tab.can_go_forward());

        assert!(tab.go_back());
        assert_eq!(tab.path(), Path::new(r"C:\Users"));
        assert!(tab.can_go_forward());

        assert!(tab.go_forward());
        assert_eq!(tab.path(), Path::new(r"C:\Users\re"));

        assert!(tab.go_up());
        assert_eq!(tab.path(), Path::new(r"C:\Users"));
    }

    #[test]
    fn recursive_orthogonal_splits_and_folding() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\"));
        let p1 = ws.active_pane_id();
        assert!(!ws.is_split());

        // Split horizontally -> [p1, p2]
        let p2 = ws.split_pane(p1, SplitDirection::Horizontal).unwrap();
        assert_eq!(ws.pane_ids(), vec![p1, p2]);
        assert_eq!(ws.active_pane_id(), p2);

        // Split horizontally again -> [p1, p2, p3] in same horizontal branch
        let p3 = ws.split_pane(p2, SplitDirection::Horizontal).unwrap();
        assert_eq!(ws.pane_ids(), vec![p1, p2, p3]);
        match ws.split_root() {
            SplitNode::Branch {
                orientation: SplitDirection::Horizontal,
                children,
                ..
            } => assert_eq!(children.len(), 3),
            other => panic!("expected 3-child horizontal root, got {other:?}"),
        }

        // Split p2 vertically -> nested orthogonal branch [p2, p4] inside root
        let p4 = ws.split_pane(p2, SplitDirection::Vertical).unwrap();
        assert_eq!(ws.pane_ids(), vec![p1, p2, p4, p3]);
        assert_eq!(ws.pane_count(), 4);

        // Closing p4 folds the vertical branch back to Leaf(p2)
        assert!(ws.close_pane(p4));
        assert_eq!(ws.pane_ids(), vec![p1, p2, p3]);

        // Closing p2 and p3 folds root back to Leaf(p1)
        assert!(ws.close_pane(p2));
        assert!(ws.close_pane(p3));
        assert_eq!(ws.pane_ids(), vec![p1]);
        assert_eq!(ws.split_root(), &SplitNode::Leaf(p1));

        // Cannot close the last remaining pane
        assert!(!ws.close_pane(p1));
    }

    #[test]
    fn closing_last_tab_in_split_pane_closes_pane() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\"));
        let p1 = ws.active_pane_id();
        let p2 = ws.split_pane(p1, SplitDirection::Horizontal).unwrap();
        let (tab_closed, pane_closed) = ws.close_tab_or_pane(p2, 0);
        assert!(!tab_closed);
        assert!(pane_closed);
        assert_eq!(ws.pane_count(), 1);
        assert_eq!(ws.active_pane_id(), p1);
    }

    #[test]
    fn close_other_left_and_right_tabs() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\a"));
        let p = ws.active_pane_id();
        ws.open_new_tab(p, PathBuf::from(r"C:\b"));
        ws.open_new_tab(p, PathBuf::from(r"C:\c"));
        ws.open_new_tab(p, PathBuf::from(r"C:\d"));
        // Active is index 3 (d). Close to the right of 2 (c) -> removes d, active moves to 2.
        assert_eq!(ws.close_tabs_to_right(p, 2), (true, true));
        assert_eq!(ws.pane(p).unwrap().tabs().len(), 3);
        assert_eq!(ws.pane(p).unwrap().active_tab_index(), 2);

        // Close to the left of 1 (b) -> removes a, active stays on c (now index 1).
        assert_eq!(ws.close_tabs_to_left(p, 1), (true, false));
        assert_eq!(ws.pane(p).unwrap().tabs().len(), 2);
        assert_eq!(ws.pane(p).unwrap().active_tab_index(), 1);
        assert_eq!(ws.pane(p).unwrap().active_tab().path(), Path::new(r"C:\c"));

        // Close other tabs keeping 0 (b) -> active changes to b (index 0).
        assert_eq!(ws.close_other_tabs(p, 0), (true, true));
        assert_eq!(ws.pane(p).unwrap().tabs().len(), 1);
        assert_eq!(ws.pane(p).unwrap().active_tab().path(), Path::new(r"C:\b"));
    }

    #[test]
    fn close_other_panes_keeps_only_target() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\"));
        let p1 = ws.active_pane_id();
        let p2 = ws.split_pane(p1, SplitDirection::Horizontal).unwrap();
        let p3 = ws.split_pane(p2, SplitDirection::Vertical).unwrap();
        let removed = ws.close_other_panes(p2);
        assert_eq!(removed, vec![p1, p3]);
        assert_eq!(ws.pane_count(), 1);
        assert_eq!(ws.active_pane_id(), p2);
        assert_eq!(ws.split_root(), &SplitNode::Leaf(p2));
        assert!(ws.close_other_panes(p2).is_empty());
    }

    #[test]
    fn sidebar_toggle_switches_between_expanded_and_collapsed_rail() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\"));
        assert_eq!(ws.sidebar_mode(), SidebarMode::Expanded);
        assert!(ws.sidebar_expanded());

        ws.toggle_sidebar();
        assert_eq!(ws.sidebar_mode(), SidebarMode::Rail);
        assert!(!ws.sidebar_expanded());

        ws.toggle_sidebar();
        assert_eq!(ws.sidebar_mode(), SidebarMode::Expanded);

        ws.hide_sidebar();
        assert!(ws.sidebar_hidden());
        assert!(!ws.sidebar_expanded());

        ws.toggle_sidebar();
        assert_eq!(ws.sidebar_mode(), SidebarMode::Expanded);
    }

    #[test]
    fn multi_select_toggle_range_and_select_all() {
        let mut tab = PaneTab::new(1, PathBuf::from(r"C:\"));
        let items: Vec<PathBuf> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|n| PathBuf::from(format!(r"C:\{n}")))
            .collect();

        tab.set_selected_path(Some(items[0].clone()));
        assert_eq!(tab.selected_count(), 1);

        tab.select_range(&items, &items[2]);
        assert_eq!(tab.selected_count(), 3);
        assert!(tab.selected_paths().contains(&items[1]));

        tab.toggle_select(items[1].clone());
        assert_eq!(tab.selected_count(), 2);
        assert!(!tab.selected_paths().contains(&items[1]));

        tab.select_all(&items);
        assert_eq!(tab.selected_count(), 4);

        tab.clear_selection();
        assert_eq!(tab.selected_count(), 0);
    }

    #[test]
    fn non_contiguous_focus_and_space_toggle() {
        let mut tab = PaneTab::new(1, PathBuf::from(r"C:\"));
        let a = PathBuf::from(r"C:\a");
        let b = PathBuf::from(r"C:\b");
        let c = PathBuf::from(r"C:\c");

        tab.set_selected_path(Some(a.clone()));
        tab.set_focused_path(Some(c.clone()));
        assert_eq!(tab.selected_count(), 1);
        assert_eq!(tab.focused_path(), Some(c.as_path()));

        assert!(tab.toggle_focused_selection());
        assert_eq!(tab.selected_count(), 2);
        assert!(tab.selected_paths().contains(&a));
        assert!(tab.selected_paths().contains(&c));
        assert!(!tab.selected_paths().contains(&b));
    }

    #[test]
    fn tab_reorder_cross_pane_move_and_extract() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\one"));
        let p1 = ws.active_pane_id();
        ws.open_new_tab(p1, PathBuf::from(r"C:\two"));
        ws.open_new_tab(p1, PathBuf::from(r"C:\three"));
        let id1 = ws.pane(p1).unwrap().tabs()[0].id();
        let id3 = ws.pane(p1).unwrap().tabs()[2].id();

        assert!(ws.reorder_tab(p1, 0, 2));
        assert_eq!(ws.pane(p1).unwrap().tabs()[2].id(), id1);

        let p2 = ws
            .split_pane(p1, SplitDirection::Horizontal)
            .expect("split pane");
        assert!(ws.move_tab_to_pane(p1, id3, p2, Some(0)));
        assert_eq!(ws.pane(p2).unwrap().tabs()[0].id(), id3);

        let extracted = ws.extract_tab(p2, id3).expect("extract tab");
        assert_eq!(extracted.id(), id3);
    }
}
