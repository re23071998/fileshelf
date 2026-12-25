//! Quick-Open style search popup anchored below the title-bar search input.
//!
//! Displays matches in two categories without filtering or altering the active file panel:
//! - **In this folder**: instant fuzzy/substring/filter matches in the current directory.
//! - **In subfolders**: debounced, cancellable async BFS scan of subdirectories below the
//!   current directory, streaming top-scored results with relative paths and character highlights.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel as channel;
use fe_core::{FileEntry, SearchMatch, SearchQuery, VirtualLocation, attrs, highlight_runs};
use fe_win::ImageKind;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{
    ActiveTheme, Icon,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dnd::{
    DragPreview, DraggedItems, can_drop_into_dir, can_drop_paths_into_dir, drop_target_style,
};
use crate::shell::ExplorerShell;

const MAX_IN_FOLDER_RESULTS: usize = 100;
const MAX_SUBFOLDER_RESULTS: usize = 150;
const MAX_SCAN_ENTRIES: usize = 150_000;
const DEBOUNCE_MS: u64 = 60;
const STREAM_INTERVAL_MS: u64 = 65;

#[derive(Clone, Debug)]
pub(crate) struct TempSearchView {
    pub(crate) query: String,
    pub(crate) root_dir: PathBuf,
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) complete: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct SearchResultItem {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) rel_dir: String,
    pub(crate) is_dir: bool,
    pub(crate) score: i32,
    pub(crate) name_indices: Vec<usize>,
    pub(crate) rel_dir_indices: Vec<usize>,
}

enum SubfolderScanMsg {
    Snapshot(Vec<SearchResultItem>),
    Done(Vec<SearchResultItem>),
}

pub(crate) struct SearchPopupState {
    pub(crate) open: bool,
    pub(crate) query: String,
    pub(crate) active_dir: Option<PathBuf>,
    pub(crate) in_folder: Vec<SearchResultItem>,
    pub(crate) in_subfolders: Vec<SearchResultItem>,
    pub(crate) scanning: bool,
    pub(crate) selected_index: usize,
    pub(crate) scroll_handle: ScrollHandle,
    cancel: Option<Arc<AtomicBool>>,
    _task: Option<Task<()>>,
}

impl Default for SearchPopupState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            active_dir: None,
            in_folder: Vec::new(),
            in_subfolders: Vec::new(),
            scanning: false,
            selected_index: 0,
            scroll_handle: ScrollHandle::new(),
            cancel: None,
            _task: None,
        }
    }
}

impl SearchPopupState {
    pub(crate) fn total_count(&self) -> usize {
        self.in_folder.len() + self.in_subfolders.len()
    }

    pub(crate) fn item_at(&self, index: usize) -> Option<&SearchResultItem> {
        if index < self.in_folder.len() {
            self.in_folder.get(index)
        } else {
            self.in_subfolders.get(index - self.in_folder.len())
        }
    }

    pub(crate) fn cancel_scan(&mut self) {
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self._task = None;
        self.scanning = false;
    }

    pub(crate) fn clear(&mut self) {
        self.cancel_scan();
        self.open = false;
        self.query.clear();
        self.in_folder.clear();
        self.in_subfolders.clear();
        self.selected_index = 0;
    }
}

fn search_icon_cache_key(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "__folder__@24".to_string();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if fe_win::has_unique_icon(ext.as_deref()) {
        return format!("path:{}@24", path.to_string_lossy());
    }
    match ext {
        Some(ext) if !ext.is_empty() => format!("ext:{ext}@24"),
        _ => "__file__@24".to_string(),
    }
}

fn render_highlighted_text(
    text: &str,
    indices: &[usize],
    base_color: Hsla,
    highlight_color: Hsla,
    bold_match: bool,
) -> impl IntoElement {
    let runs = highlight_runs(text, indices);
    h_flex()
        .items_center()
        .flex_shrink_0()
        .children(runs.into_iter().map(move |(chunk, matched)| {
            div()
                .whitespace_nowrap()
                .text_color(if matched { highlight_color } else { base_color })
                .when(matched && bold_match, |d| d.font_weight(FontWeight::BOLD))
                .child(chunk)
        }))
}

impl ExplorerShell {
    /// Update search query from the title-bar search input: immediately matches items in the
    /// current folder and kicks off a debounced async recursive scan for subfolders.
    pub(crate) fn update_search_query(&mut self, raw: String, cx: &mut Context<Self>) {
        self.search_popup.query = raw.clone();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.search_popup.cancel_scan();
            self.search_popup.open = false;
            self.search_popup.in_folder.clear();
            self.search_popup.in_subfolders.clear();
            self.search_popup.selected_index = 0;
            cx.notify();
            return;
        }

        let parsed = SearchQuery::parse(trimmed);
        if parsed.is_empty() {
            self.search_popup.cancel_scan();
            self.search_popup.open = false;
            self.search_popup.in_folder.clear();
            self.search_popup.in_subfolders.clear();
            self.search_popup.selected_index = 0;
            cx.notify();
            return;
        }

        self.search_popup.open = true;
        self.search_popup.selected_index = 0;

        // 1. Instant match against the active pane's current folder entries ("In this folder").
        let pane_id = self.workspace.active_pane_id();
        let root_dir = self.active_dir();
        let mut in_folder = Vec::new();
        let show_extensions = self.workspace.active_pane().active_tab().show_extensions();
        if let Some(listing) = self.listings.get(&pane_id) {
            for entry in &listing.entries {
                let name = entry.display_name(show_extensions);
                let raw_name = entry.name();
                let m = parsed
                    .match_item(name, "", entry.is_dir())
                    .or_else(|| {
                        if name != raw_name {
                            parsed.match_item(raw_name, "", entry.is_dir())
                        } else {
                            None
                        }
                    });
                if let Some(SearchMatch {
                    score,
                    name_indices,
                    rel_dir_indices,
                }) = m
                {
                    in_folder.push(SearchResultItem {
                        path: entry.path().to_path_buf(),
                        name: name.to_string(),
                        rel_dir: String::new(),
                        is_dir: entry.is_dir(),
                        score,
                        name_indices,
                        rel_dir_indices,
                    });
                }
            }
        }
        in_folder.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        in_folder.truncate(MAX_IN_FOLDER_RESULTS);
        self.search_popup.in_folder = in_folder;

        // 2. Async recursive subfolder scan ("In subfolders") for real filesystem directories.
        self.search_popup.cancel_scan();
        let is_virtual = VirtualLocation::from_path(&root_dir).is_some();
        let is_archive = crate::archive_view::split(&root_dir).is_some();
        if is_virtual || is_archive || !root_dir.is_dir() {
            self.search_popup.in_subfolders.clear();
            self.search_popup.scanning = false;
            cx.notify();
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.search_popup.cancel = Some(cancel.clone());
        self.search_popup.scanning = true;
        // Keep any existing subfolder matches that still satisfy the updated query while the
        // new scan runs so the popup height doesn't collapse and bounce on every keystroke.
        self.search_popup.in_subfolders.retain_mut(|item| {
            if let Some(m) = parsed.match_item(&item.name, &item.rel_dir, item.is_dir) {
                item.score = m.score;
                item.name_indices = m.name_indices;
                item.rel_dir_indices = m.rel_dir_indices;
                true
            } else {
                false
            }
        });
        sort_and_trim(&mut self.search_popup.in_subfolders, MAX_SUBFOLDER_RESULTS);

        let active_tab = self.workspace.active_pane().active_tab();
        let show_hidden = active_tab.show_hidden();
        let show_dotfiles = active_tab.show_dotfiles();
        let query_bg = parsed;
        let root_bg = root_dir.clone();

        let task = cx.spawn(async move |this, cx| {
            // Short debounce so fast typing doesn't spawn redundant directory walks.
            cx.background_executor()
                .timer(Duration::from_millis(DEBOUNCE_MS))
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }

            let (tx, rx) = channel::unbounded::<SubfolderScanMsg>();
            let cancel_thread = cancel.clone();
            std::thread::spawn(move || {
                scan_subfolders_bfs(
                    &root_bg,
                    &query_bg,
                    show_hidden,
                    show_dotfiles,
                    &cancel_thread,
                    &tx,
                );
            });

            loop {
                let rx_bg = rx.clone();
                let msg = cx.background_spawn(async move { rx_bg.recv().ok() }).await;
                let Some(msg) = msg else {
                    break;
                };
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                match msg {
                    SubfolderScanMsg::Snapshot(items) => {
                        let ok = this.update(cx, |shell, cx| {
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            shell.search_popup.in_subfolders = items;
                            let total = shell.search_popup.total_count();
                            if total > 0 && shell.search_popup.selected_index >= total {
                                shell.search_popup.selected_index = total - 1;
                            }
                            cx.notify();
                        });
                        if ok.is_err() {
                            break;
                        }
                    }
                    SubfolderScanMsg::Done(items) => {
                        let _ = this.update(cx, |shell, cx| {
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            shell.search_popup.in_subfolders = items;
                            shell.search_popup.scanning = false;
                            let total = shell.search_popup.total_count();
                            if total > 0 && shell.search_popup.selected_index >= total {
                                shell.search_popup.selected_index = total - 1;
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });
        self.search_popup._task = Some(task);
        cx.notify();
    }

    /// Clear search query and popup whenever the active pane's directory changes.
    pub(crate) fn sync_search_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cur_dir = self.active_dir();
        if self.search_popup.active_dir.as_deref() == Some(cur_dir.as_path()) {
            return;
        }
        let had_prev = self.search_popup.active_dir.is_some();
        self.search_popup.active_dir = Some(cur_dir);
        if !had_prev {
            return;
        }
        let has_input = !self.search_input.read(cx).value().is_empty();
        if self.search_popup.open || !self.search_popup.query.is_empty() || has_input {
            self.search_popup.clear();
            self.search_editing = false;
            if has_input {
                cx.defer_in(window, |this, window, cx| {
                    this.search_input.update(cx, |input, cx| {
                        input.set_value(String::new(), window, cx);
                    });
                });
            }
        }
    }

    pub(crate) fn close_search_popup(
        &mut self,
        clear_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_popup.cancel_scan();
        self.search_popup.open = false;
        self.search_editing = false;
        if clear_input {
            self.search_popup.clear();
            self.search_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn handle_search_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();

        match key {
            "escape" => {
                window.prevent_default();
                cx.stop_propagation();
                self.close_search_popup(false, window, cx);
                return;
            }
            "down" => {
                window.prevent_default();
                cx.stop_propagation();
                self.move_search_selection(1, cx);
                return;
            }
            "up" => {
                window.prevent_default();
                cx.stop_propagation();
                self.move_search_selection(-1, cx);
                return;
            }
            "enter" if mods.alt => {
                if let Some(item) = self.selected_search_item() {
                    window.prevent_default();
                    cx.stop_propagation();
                    fe_win::properties(&item.path);
                }
                return;
            }
            "enter" if mods.shift && !mods.control && !mods.alt => {
                if !self.search_input.read(cx).value().trim().is_empty() {
                    window.prevent_default();
                    cx.stop_propagation();
                    self.open_search_results_in_virtual_view(window, cx);
                }
                return;
            }
            "enter" => {
                if self.search_popup.open && self.search_popup.total_count() > 0 {
                    if let Some(item) = self.selected_search_item() {
                        window.prevent_default();
                        cx.stop_propagation();
                        if mods.control {
                            self.reveal_search_result(item.path, window, cx);
                        } else {
                            self.activate_search_result(item.path, item.is_dir, window, cx);
                        }
                    }
                }
                return;
            }
            _ => {}
        }

        // File operation shortcuts targeting the highlighted search result.
        let Some(selected) = self.selected_search_item() else {
            return;
        };

        let (input_has_sel, input_at_end) = {
            let st = self.search_input.read(cx);
            let range = st.selected_range();
            (!range.is_empty(), range.end >= st.value().len())
        };

        match key {
            "c" if mods.control && mods.shift && !mods.alt => {
                window.prevent_default();
                cx.stop_propagation();
                self.copy_paths_as_text(vec![selected.path], window, cx);
            }
            "c" if mods.control && !mods.shift && !mods.alt && !input_has_sel => {
                window.prevent_default();
                cx.stop_propagation();
                self.copy_paths_to_clipboard(vec![selected.path], window, cx);
            }
            "x" if mods.control && !mods.shift && !mods.alt && !input_has_sel => {
                window.prevent_default();
                cx.stop_propagation();
                self.cut_paths_to_clipboard(vec![selected.path], window, cx);
            }
            "delete" if mods.shift && !mods.control && !mods.alt => {
                window.prevent_default();
                cx.stop_propagation();
                self.close_search_popup(false, window, cx);
                self.request_delete_paths(vec![selected.path], true, window, cx);
            }
            "delete" if !mods.control && !mods.alt && !input_has_sel && input_at_end => {
                window.prevent_default();
                cx.stop_propagation();
                self.close_search_popup(false, window, cx);
                self.request_delete_paths(vec![selected.path], false, window, cx);
            }
            _ => {}
        }
    }

    pub(crate) fn selected_search_item(&self) -> Option<SearchResultItem> {
        if !self.search_popup.open || self.search_popup.total_count() == 0 {
            return None;
        }
        self.search_popup
            .item_at(self.search_popup.selected_index)
            .cloned()
    }

    pub(crate) fn search_input_has_selection(&self, cx: &App) -> bool {
        !self.search_input.read(cx).selected_range().is_empty()
    }

    pub(crate) fn search_input_cursor_at_end(&self, cx: &App) -> bool {
        let st = self.search_input.read(cx);
        st.selected_range().end >= st.value().len()
    }

    pub(crate) fn move_search_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let total = self.search_popup.total_count();
        if total == 0 {
            return;
        }
        self.search_popup.open = true;
        let cur = self.search_popup.selected_index as isize;
        let next = (cur + delta).rem_euclid(total as isize) as usize;
        self.search_popup.selected_index = next;
        self.scroll_search_selection_into_view();
        cx.notify();
    }

    fn scroll_search_selection_into_view(&self) {
        // Compute flat child index including section headers so ScrollHandle scrolls accurately.
        let sel = self.search_popup.selected_index;
        let in_folder_len = self.search_popup.in_folder.len();
        let mut child_ix = sel;
        if in_folder_len > 0 {
            child_ix += 1; // "In this folder" header
        }
        if sel >= in_folder_len {
            child_ix += 1; // "In subfolders" header
        }
        self.search_popup.scroll_handle.scroll_to_item(child_ix);
    }

    pub(crate) fn activate_search_result(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        self.close_search_popup(true, window, cx);
        self.open_item(pane_id, path, is_dir, window, cx);
    }

    pub(crate) fn reveal_search_result(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        self.close_search_popup(true, window, cx);
        if let Some(parent) = path.parent().map(Path::to_path_buf) {
            self.navigate_pane(pane_id, parent, window, cx);
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.active_tab_mut().set_selected_path(Some(path));
            }
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn open_search_results_in_virtual_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = self.search_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let mut paths = Vec::with_capacity(
            self.search_popup.in_folder.len() + self.search_popup.in_subfolders.len(),
        );
        let mut seen = HashSet::new();
        for item in self
            .search_popup
            .in_folder
            .iter()
            .chain(self.search_popup.in_subfolders.iter())
        {
            if seen.insert(item.path.to_string_lossy().to_ascii_lowercase()) {
                paths.push(item.path.clone());
            }
        }
        let complete = !self.search_popup.scanning;
        let root_dir = self.active_dir();
        self.next_temp_search_id = self.next_temp_search_id.saturating_add(1);
        let virtual_path =
            VirtualLocation::search_results_path(self.next_temp_search_id, &query);
        self.temp_search_views.insert(
            virtual_path.clone(),
            TempSearchView {
                query,
                root_dir,
                paths,
                complete,
            },
        );
        let pane_id = self.workspace.active_pane_id();
        self.close_search_popup(true, window, cx);
        self.navigate_pane(pane_id, virtual_path, window, cx);
    }

    /// Render the Quick-Open style search results popover anchored beneath the title-bar search box.
    pub(crate) fn render_search_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.search_editing || !self.search_popup.open {
            return None;
        }

        let in_folder = self.search_popup.in_folder.clone();
        let in_subfolders = self.search_popup.in_subfolders.clone();
        let scanning = self.search_popup.scanning;
        let selected_ix = self.search_popup.selected_index;
        let scroll_handle = self.search_popup.scroll_handle.clone();

        let has_in_folder = !in_folder.is_empty();
        let has_subfolders = !in_subfolders.is_empty();
        let is_empty = !has_in_folder && !has_subfolders;

        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let match_color = cx.theme().primary;
        let row_active_bg = cx.theme().accent;
        let row_hover_bg = cx.theme().list_hover;

        let mut rows: Vec<AnyElement> = Vec::new();

        if has_in_folder {
            rows.push(
                h_flex()
                    .w_full()
                    .h(px(26.0))
                    .flex_shrink_0()
                    .px(px(10.0))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted_fg)
                            .child("In this folder"),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(muted_fg.opacity(0.7))
                            .child(format!("{}", in_folder.len())),
                    )
                    .into_any_element(),
            );

            for (i, item) in in_folder.iter().enumerate() {
                rows.push(self.render_search_result_row(
                    i,
                    item,
                    selected_ix == i,
                    fg,
                    muted_fg,
                    match_color,
                    row_active_bg,
                    row_hover_bg,
                    cx,
                ));
            }
        }

        if has_subfolders || scanning {
            rows.push(
                h_flex()
                    .w_full()
                    .h(px(26.0))
                    .flex_shrink_0()
                    .px(px(10.0))
                    .when(has_in_folder, |el| {
                        el.mt(px(6.0))
                            .pt(px(4.0))
                            .border_t_1()
                            .border_color(cx.theme().border)
                    })
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted_fg)
                            .child("In subfolders"),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(muted_fg.opacity(0.7))
                            .child(if scanning {
                                if has_subfolders {
                                    format!("{} · Searching…", in_subfolders.len())
                                } else {
                                    "Searching…".to_string()
                                }
                            } else {
                                format!("{}", in_subfolders.len())
                            }),
                    )
                    .into_any_element(),
            );

            let offset = in_folder.len();
            for (j, item) in in_subfolders.iter().enumerate() {
                let flat_ix = offset + j;
                rows.push(self.render_search_result_row(
                    flat_ix,
                    item,
                    selected_ix == flat_ix,
                    fg,
                    muted_fg,
                    match_color,
                    row_active_bg,
                    row_hover_bg,
                    cx,
                ));
            }
        }

        if is_empty && !scanning {
            rows.push(
                div()
                    .w_full()
                    .py(px(14.0))
                    .px(px(12.0))
                    .text_size(px(12.0))
                    .text_color(muted_fg)
                    .child("No matching files or folders")
                    .into_any_element(),
            );
        }

        let left_hints: &[(&str, &str)] = &[
            ("Enter", "Open"),
            ("Ctrl+Enter", "Location"),
            ("Ctrl+C", "Copy"),
            ("Ctrl+X", "Cut"),
        ];

        let border_color = cx.theme().border;
        let secondary_bg = cx.theme().secondary;
        let render_hint = move |key: &'static str, label: &'static str| {
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(4.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(secondary_bg)
                        .border_1()
                        .border_color(border_color)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted_fg)
                        .child(key),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(muted_fg)
                        .child(label),
                )
        };

        let shortcut_footer = h_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_x(px(10.0))
            .px(px(10.0))
            .py(px(6.0))
            .border_t_1()
            .border_color(border_color)
            .rounded_b(px(6.0))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(10.0))
                    .gap_y(px(4.0))
                    .children(left_hints.iter().map(|&(k, l)| render_hint(k, l))),
            )
            .child(render_hint("Esc", "Close"));

        Some(
            deferred(
                v_flex()
                    .id("search-results-popup")
                    .absolute()
                    .top(px(30.0))
                    .left_0()
                    .right_0()
                    .max_h(px(450.0))
                    .pt(px(6.0))
                    .rounded(px(6.0))
                    .bg(cx.theme().popover)
                    .text_color(cx.theme().popover_foreground)
                    .border_1()
                    .border_color(border_color)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        // Prevent the search Input from losing focus before row click runs.
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(
                        v_flex()
                            .id("search-results-scroll")
                            .w_full()
                            .max_h(px(384.0))
                            .px(px(8.0))
                            .pb(px(6.0))
                            .gap(px(2.0))
                            .overflow_y_scroll()
                            .track_scroll(&scroll_handle)
                            .children(rows),
                    )
                    .child(shortcut_footer),
            )
            .with_priority(30)
            .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_search_result_row(
        &self,
        flat_ix: usize,
        item: &SearchResultItem,
        is_selected: bool,
        fg: Hsla,
        muted_fg: Hsla,
        match_color: Hsla,
        row_active_bg: Hsla,
        row_hover_bg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cache_key = search_icon_cache_key(&item.path, item.is_dir);
        let shell_icon = match self.icon_cache.get(&cache_key) {
            Some(cached) => cached.clone(),
            None => {
                self.icon_pool.request(
                    cache_key,
                    item.path.clone(),
                    24,
                    ImageKind::Icon,
                );
                None
            }
        };
        let drag_icon = shell_icon.clone();

        let icon_el: AnyElement = div()
            .size(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(if let Some(render_img) = shell_icon {
                img(render_img).size(px(16.0)).into_any_element()
            } else {
                Icon::new(if item.is_dir {
                    AssetIcon::Folder
                } else {
                    AssetIcon::File
                })
                .size(px(15.0))
                .text_color(muted_fg)
                .into_any_element()
            })
            .into_any_element();

        let click_path = item.path.clone();
        let click_is_dir = item.is_dir;
        let reveal_path = item.path.clone();
        let drop_path = item.path.clone();
        let can_accept_drop = item.is_dir
            || (!crate::archive_view::is_inside_archive_by_name(&item.path)
                && crate::archive_view::is_editable_by_name(&item.path));
        let drag_payload = DraggedItems {
            paths: vec![item.path.clone()],
            primary_name: item.name.clone(),
            is_dir: item.is_dir,
            icon: drag_icon,
        };
        let has_rel = !item.rel_dir.is_empty();

        h_flex()
            .id(("search-res", flat_ix))
            .w_full()
            .h(px(30.0))
            .flex_shrink_0()
            .px(px(10.0))
            .gap(px(8.0))
            .items_center()
            .rounded(px(5.0))
            .cursor_default()
            .text_size(px(12.5))
            .when(is_selected, |el| el.bg(row_active_bg))
            .hover(move |s| {
                if is_selected {
                    s.bg(row_active_bg)
                } else {
                    s.bg(row_hover_bg)
                }
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.search_popup.selected_index != flat_ix {
                    this.search_popup.selected_index = flat_ix;
                    cx.notify();
                }
            }))
            .on_drag(drag_payload, |d, offset, _, cx| {
                cx.new(|_| DragPreview::from_dragged(d, offset))
            })
            .external_drag_payload::<DraggedItems>(|d, _, _| d.to_external_payload())
            .when(can_accept_drop, |row| {
                let dest_over = drop_path.clone();
                let dest_ext_over = drop_path.clone();
                let dest_drop = drop_path.clone();
                let dest_ext = drop_path.clone();
                row.drag_over::<DraggedItems>(move |style, dragged, window, cx| {
                    if can_drop_into_dir(dragged, &dest_over, window.modifiers()) {
                        drop_target_style(style, cx)
                    } else {
                        style
                    }
                })
                .drag_over::<ExternalPaths>(move |style, external, window, cx| {
                    if can_drop_paths_into_dir(external.paths(), &dest_ext_over, window.modifiers())
                    {
                        drop_target_style(style, cx)
                    } else {
                        style
                    }
                })
                .on_drop::<DraggedItems>(cx.listener(move |this, dragged: &DraggedItems, window, cx| {
                    cx.stop_propagation();
                    this.handle_item_drop(dragged.paths.clone(), dest_drop.clone(), window, cx);
                }))
                .on_drop::<ExternalPaths>(cx.listener(
                    move |this, external: &ExternalPaths, window, cx| {
                        cx.stop_propagation();
                        this.handle_item_drop(
                            external.paths().to_vec(),
                            dest_ext.clone(),
                            window,
                            cx,
                        );
                    },
                ))
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                if ev.modifiers().control {
                    this.reveal_search_result(click_path.clone(), window, cx);
                } else {
                    this.activate_search_result(click_path.clone(), click_is_dir, window, cx);
                }
            }))
            .child(icon_el)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .gap(px(8.0))
                    .child(render_highlighted_text(
                        &item.name,
                        &item.name_indices,
                        fg,
                        match_color,
                        true,
                    ))
                    .when(has_rel, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .text_color(muted_fg.opacity(0.6))
                                .child("—"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(11.5))
                                .child(render_highlighted_text(
                                    &item.rel_dir,
                                    &item.rel_dir_indices,
                                    muted_fg,
                                    match_color,
                                    false,
                                )),
                        )
                    }),
            )
            .when(is_selected, |el| {
                el.child(
                    Button::new(("search-reveal", flat_ix))
                        .ghost()
                        .p_0()
                        .tab_stop(false)
                        .size(px(20.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.0))
                        .opacity(0.85)
                        .tooltip("Open file location (Ctrl+Enter)")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.reveal_search_result(reveal_path.clone(), window, cx);
                            }),
                        )
                        .child(
                            Icon::new(AssetIcon::FolderSearch)
                                .size(px(13.0))
                                .text_color(muted_fg),
                        ),
                )
            })
            .into_any_element()
    }
}

/// Breadth-first recursive scan of subdirectories below `root` using Win32 `FindFirstFileExW`
/// (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`), streaming ranked snapshots.
fn scan_subfolders_bfs(
    root: &Path,
    query: &SearchQuery,
    show_hidden: bool,
    show_dotfiles: bool,
    cancel: &AtomicBool,
    tx: &channel::Sender<SubfolderScanMsg>,
) {
    let mut queue: VecDeque<(PathBuf, String)> = VecDeque::new();

    // Seed queue with direct subdirectories of `root` (direct children are already in "In this folder").
    fe_win::for_each_dir_entry(root, |name, file_attrs| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if (file_attrs & attrs::DIRECTORY) == 0 || (file_attrs & attrs::REPARSE_POINT) != 0 {
            return true;
        }
        if (file_attrs & (attrs::HIDDEN | attrs::SYSTEM)) == (attrs::HIDDEN | attrs::SYSTEM) {
            return true;
        }
        if !show_dotfiles && name.starts_with('.') {
            return true;
        }
        if !show_hidden && (file_attrs & attrs::HIDDEN) != 0 {
            return true;
        }
        queue.push_back((root.join(name), name.to_string()));
        true
    });
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let mut matches: Vec<SearchResultItem> = Vec::new();
    let mut visited = 0usize;
    let mut last_flush = Instant::now();
    let mut dirty = false;

    while let Some((dir, rel_dir)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || visited >= MAX_SCAN_ENTRIES {
            break;
        }

        fe_win::for_each_dir_entry(&dir, |name, file_attrs| {
            if cancel.load(Ordering::Relaxed) || visited >= MAX_SCAN_ENTRIES {
                return false;
            }
            visited += 1;

            if (file_attrs & (attrs::HIDDEN | attrs::SYSTEM)) == (attrs::HIDDEN | attrs::SYSTEM) {
                return true;
            }
            if !show_dotfiles && name.starts_with('.') {
                return true;
            }

            let is_dir = (file_attrs & attrs::DIRECTORY) != 0;
            let is_reparse = (file_attrs & attrs::REPARSE_POINT) != 0;
            if is_dir && is_reparse {
                return true;
            }
            if !show_hidden && (file_attrs & attrs::HIDDEN) != 0 {
                return true;
            }

            let path = dir.join(name);
            if let Some(SearchMatch {
                score,
                name_indices,
                rel_dir_indices,
            }) = query.match_item(name, &rel_dir, is_dir)
            {
                matches.push(SearchResultItem {
                    path: path.clone(),
                    name: name.to_string(),
                    rel_dir: rel_dir.clone(),
                    is_dir,
                    score,
                    name_indices,
                    rel_dir_indices,
                });
                dirty = true;
                if matches.len() > MAX_SUBFOLDER_RESULTS * 3 {
                    sort_and_trim(&mut matches, MAX_SUBFOLDER_RESULTS);
                }
            }

            if is_dir && !is_reparse {
                let child_rel = format!("{rel_dir}\\{name}");
                queue.push_back((path, child_rel));
            }
            true
        });

        if dirty && last_flush.elapsed() >= Duration::from_millis(STREAM_INTERVAL_MS) {
            sort_and_trim(&mut matches, MAX_SUBFOLDER_RESULTS);
            let _ = tx.send(SubfolderScanMsg::Snapshot(matches.clone()));
            last_flush = Instant::now();
            dirty = false;
        }
    }

    if !cancel.load(Ordering::Relaxed) {
        sort_and_trim(&mut matches, MAX_SUBFOLDER_RESULTS);
        let _ = tx.send(SubfolderScanMsg::Done(matches));
    }
}

fn sort_and_trim(items: &mut Vec<SearchResultItem>, limit: usize) {
    items.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items.truncate(limit);
}

/// Hydrate a temporary search results view into `FileEntry` batches. If the popup scan was still
/// running when opened, continues scanning subdirectories below `view.root_dir`.
pub(crate) fn stream_temp_search_entries<F>(
    view: &TempSearchView,
    show_hidden: bool,
    show_dotfiles: bool,
    cancel: &AtomicBool,
    mut on_batch: F,
) where
    F: FnMut(Vec<FileEntry>),
{
    let mut seen: HashSet<String> = HashSet::with_capacity(view.paths.len());
    let mut batch: Vec<FileEntry> = Vec::with_capacity(64);

    for path in &view.paths {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let key = path.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if let Some(entry) = fe_win::file_entry_from_path(path.clone(), None) {
            batch.push(entry);
            if batch.len() >= 100 {
                on_batch(std::mem::take(&mut batch));
            }
        }
    }
    if !batch.is_empty() {
        on_batch(std::mem::take(&mut batch));
    }

    if view.complete
        || VirtualLocation::from_path(&view.root_dir).is_some()
        || crate::archive_view::split(&view.root_dir).is_some()
        || !view.root_dir.is_dir()
    {
        return;
    }

    let query = SearchQuery::parse(&view.query);
    if query.is_empty() {
        return;
    }

    let mut queue: VecDeque<(PathBuf, String)> = VecDeque::new();
    fe_win::for_each_dir_entry(&view.root_dir, |name, file_attrs| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if (file_attrs & attrs::DIRECTORY) == 0 || (file_attrs & attrs::REPARSE_POINT) != 0 {
            return true;
        }
        if (file_attrs & (attrs::HIDDEN | attrs::SYSTEM)) == (attrs::HIDDEN | attrs::SYSTEM) {
            return true;
        }
        if !show_dotfiles && name.starts_with('.') {
            return true;
        }
        if !show_hidden && (file_attrs & attrs::HIDDEN) != 0 {
            return true;
        }
        queue.push_back((view.root_dir.join(name), name.to_string()));
        true
    });

    let mut visited = 0usize;
    while let Some((dir, rel_dir)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || visited >= MAX_SCAN_ENTRIES {
            break;
        }
        fe_win::for_each_dir_entry(&dir, |name, file_attrs| {
            if cancel.load(Ordering::Relaxed) || visited >= MAX_SCAN_ENTRIES {
                return false;
            }
            visited += 1;
            if (file_attrs & (attrs::HIDDEN | attrs::SYSTEM)) == (attrs::HIDDEN | attrs::SYSTEM) {
                return true;
            }
            if !show_dotfiles && name.starts_with('.') {
                return true;
            }
            let is_dir = (file_attrs & attrs::DIRECTORY) != 0;
            let is_reparse = (file_attrs & attrs::REPARSE_POINT) != 0;
            if is_dir && is_reparse {
                return true;
            }
            if !show_hidden && (file_attrs & attrs::HIDDEN) != 0 {
                return true;
            }

            let path = dir.join(name);
            if query.match_item(name, &rel_dir, is_dir).is_some() {
                let key = path.to_string_lossy().to_ascii_lowercase();
                if seen.insert(key) {
                    if let Some(entry) = fe_win::file_entry_from_path(path.clone(), None) {
                        batch.push(entry);
                        if batch.len() >= 50 {
                            on_batch(std::mem::take(&mut batch));
                        }
                    }
                }
            }
            if is_dir && !is_reparse {
                let child_rel = format!("{rel_dir}\\{name}");
                queue.push_back((path, child_rel));
            }
            true
        });
    }
    if !batch.is_empty() && !cancel.load(Ordering::Relaxed) {
        on_batch(batch);
    }
}
