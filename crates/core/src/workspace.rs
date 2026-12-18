use std::path::{Path, PathBuf};

use crate::{SortField, SortOrder};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ActivitySection {
    #[default]
    Explorer,
    Search,
    Bookmarks,
    Operations,
    Settings,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BottomTab {
    #[default]
    Operations,
    Preview,
    Terminal,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum PaneId {
    #[default]
    Primary,
    Secondary,
}

#[derive(Clone, Debug)]
pub struct PaneTab {
    id: u64,
    path: PathBuf,
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,
    selected_path: Option<PathBuf>,
    sort_field: SortField,
    sort_order: SortOrder,
}

impl PaneTab {
    pub fn new(id: u64, path: PathBuf) -> Self {
        Self {
            id,
            path,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            selected_path: None,
            sort_field: SortField::Name,
            sort_order: SortOrder::Asc,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn title(&self) -> String {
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
        self.path.parent().is_some()
    }

    pub fn selected_path(&self) -> Option<&Path> {
        self.selected_path.as_deref()
    }

    pub fn set_selected_path(&mut self, path: Option<PathBuf>) {
        self.selected_path = path;
    }

    pub fn sort_field(&self) -> SortField {
        self.sort_field
    }

    pub fn sort_order(&self) -> SortOrder {
        self.sort_order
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
        self.selected_path = None;
        true
    }

    pub fn go_back(&mut self) -> bool {
        let Some(previous) = self.back_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.path, previous);
        self.forward_stack.push(current);
        self.selected_path = None;
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.path, next);
        self.back_stack.push(current);
        self.selected_path = None;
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
}

#[derive(Clone, Debug)]
pub struct WorkspaceState {
    next_tab_id: u64,
    primary_pane: PaneState,
    secondary_pane: Option<PaneState>,
    active_pane: PaneId,
    sidebar_visible: bool,
    bottom_panel_visible: bool,
    activity: ActivitySection,
    bottom_tab: BottomTab,
}

impl WorkspaceState {
    pub fn new(initial_path: PathBuf) -> Self {
        let initial_tab = PaneTab::new(1, initial_path);
        Self {
            next_tab_id: 2,
            primary_pane: PaneState::new(PaneId::Primary, initial_tab),
            secondary_pane: None,
            active_pane: PaneId::Primary,
            sidebar_visible: true,
            bottom_panel_visible: false,
            activity: ActivitySection::Explorer,
            bottom_tab: BottomTab::Operations,
        }
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub fn primary_pane(&self) -> &PaneState {
        &self.primary_pane
    }

    pub fn secondary_pane(&self) -> Option<&PaneState> {
        self.secondary_pane.as_ref()
    }

    pub fn active_pane_id(&self) -> PaneId {
        self.active_pane
    }

    pub fn set_active_pane(&mut self, pane: PaneId) {
        if pane == PaneId::Secondary && self.secondary_pane.is_none() {
            return;
        }
        self.active_pane = pane;
    }

    pub fn pane(&self, pane: PaneId) -> Option<&PaneState> {
        match pane {
            PaneId::Primary => Some(&self.primary_pane),
            PaneId::Secondary => self.secondary_pane.as_ref(),
        }
    }

    pub fn pane_mut(&mut self, pane: PaneId) -> Option<&mut PaneState> {
        match pane {
            PaneId::Primary => Some(&mut self.primary_pane),
            PaneId::Secondary => self.secondary_pane.as_mut(),
        }
    }

    pub fn active_pane(&self) -> &PaneState {
        match self.active_pane {
            PaneId::Primary => &self.primary_pane,
            PaneId::Secondary => self.secondary_pane.as_ref().unwrap_or(&self.primary_pane),
        }
    }

    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        match self.active_pane {
            PaneId::Primary => &mut self.primary_pane,
            PaneId::Secondary => self
                .secondary_pane
                .as_mut()
                .unwrap_or(&mut self.primary_pane),
        }
    }

    pub fn open_new_tab(&mut self, pane: PaneId, path: PathBuf) {
        let id = self.alloc_tab_id();
        if let Some(target) = self.pane_mut(pane) {
            target.open_tab(PaneTab::new(id, path));
            self.active_pane = pane;
        }
    }

    pub fn is_split(&self) -> bool {
        self.secondary_pane.is_some()
    }

    pub fn toggle_split(&mut self) {
        if self.secondary_pane.is_some() {
            self.secondary_pane = None;
            self.active_pane = PaneId::Primary;
        } else {
            let current_path = self.primary_pane.active_tab().path().to_path_buf();
            let id = self.alloc_tab_id();
            self.secondary_pane = Some(PaneState::new(
                PaneId::Secondary,
                PaneTab::new(id, current_path),
            ));
            self.active_pane = PaneId::Secondary;
        }
    }

    pub fn sidebar_visible(&self) -> bool {
        self.sidebar_visible
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
    }

    pub fn bottom_panel_visible(&self) -> bool {
        self.bottom_panel_visible
    }

    pub fn toggle_bottom_panel(&mut self) {
        self.bottom_panel_visible = !self.bottom_panel_visible;
    }

    pub fn activity(&self) -> ActivitySection {
        self.activity
    }

    pub fn select_activity(&mut self, section: ActivitySection) {
        if self.activity == section && self.sidebar_visible {
            self.sidebar_visible = false;
        } else {
            self.activity = section;
            self.sidebar_visible = true;
        }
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
    fn workspace_split_and_activity_toggle() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\"));
        assert!(!ws.is_split());
        ws.toggle_split();
        assert!(ws.is_split());
        assert_eq!(ws.active_pane_id(), PaneId::Secondary);

        ws.select_activity(ActivitySection::Explorer);
        assert!(!ws.sidebar_visible());
        ws.select_activity(ActivitySection::Search);
        assert!(ws.sidebar_visible());
        assert_eq!(ws.activity(), ActivitySection::Search);
    }
}
