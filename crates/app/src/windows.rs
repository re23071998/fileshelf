//! Process-wide registry of open `ExplorerShell` windows for multi-window operations:
//! `New Window`, `Move Tab to New Window`, `Merge All Windows`, `Bring All to Front`,
//! `Cycle Through Windows`, and the `Window` title bar menu list.

use std::path::PathBuf;

use gpui_kit::*;

use crate::shell::ExplorerShell;

struct WindowEntry {
    handle: AnyWindowHandle,
    shell: WeakEntity<ExplorerShell>,
}

#[derive(Default)]
pub(crate) struct WindowRegistry {
    entries: Vec<WindowEntry>,
}

impl Global for WindowRegistry {}

#[derive(Clone)]
pub(crate) struct WindowSummary {
    pub handle: AnyWindowHandle,
    pub title: String,
    pub is_current: bool,
}

pub(crate) fn init_registry(cx: &mut App) {
    if cx.try_global::<WindowRegistry>().is_none() {
        cx.set_global(WindowRegistry::default());
    }
}

pub(crate) fn register_window(
    handle: AnyWindowHandle,
    shell: WeakEntity<ExplorerShell>,
    cx: &mut App,
) {
    init_registry(cx);
    cx.update_global::<WindowRegistry, _>(|reg, _| {
        reg.entries.retain(|e| e.shell.upgrade().is_some());
        if !reg
            .entries
            .iter()
            .any(|e| e.handle.window_id() == handle.window_id())
        {
            reg.entries.push(WindowEntry { handle, shell });
        }
    });
}

pub(crate) fn list_windows(current: WindowId, cx: &App) -> Vec<WindowSummary> {
    let Some(reg) = cx.try_global::<WindowRegistry>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in &reg.entries {
        if let Some(shell) = entry.shell.upgrade() {
            let title = shell.read(cx).workspace.active_pane().active_tab().title();
            let title = if title.is_empty() {
                "file-explorer-re".to_string()
            } else {
                title
            };
            out.push(WindowSummary {
                handle: entry.handle,
                title,
                is_current: entry.handle.window_id() == current,
            });
        }
    }
    out
}

pub(crate) fn activate_window(handle: AnyWindowHandle, cx: &mut App) {
    let _ = handle.update(cx, |_, window, _| {
        window.activate_window();
    });
}

pub(crate) fn bring_all_to_front(current: WindowId, cx: &mut App) {
    let handles: Vec<AnyWindowHandle> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter(|e| e.shell.upgrade().is_some())
                .map(|e| e.handle)
                .collect()
        })
        .unwrap_or_default();

    let mut current_handle = None;
    for h in handles {
        if h.window_id() == current {
            current_handle = Some(h);
        } else {
            activate_window(h, cx);
        }
    }
    if let Some(h) = current_handle {
        activate_window(h, cx);
    }
}

pub(crate) fn cycle_windows(current: WindowId, cx: &mut App) {
    let handles: Vec<AnyWindowHandle> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter(|e| e.shell.upgrade().is_some())
                .map(|e| e.handle)
                .collect()
        })
        .unwrap_or_default();

    if handles.len() < 2 {
        return;
    }
    let idx = handles
        .iter()
        .position(|h| h.window_id() == current)
        .unwrap_or(0);
    let next = handles[(idx + 1) % handles.len()];
    activate_window(next, cx);
}

/// Merge every tab from every other open explorer window into `target_shell`'s active pane,
/// then close the merged windows.
pub(crate) fn merge_all_windows_into(
    target_window: WindowId,
    target_shell: Entity<ExplorerShell>,
    cx: &mut App,
) {
    let others: Vec<(AnyWindowHandle, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter(|e| e.handle.window_id() != target_window)
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle, s)))
                .collect()
        })
        .unwrap_or_default();

    if others.is_empty() {
        return;
    }

    let mut collected_paths: Vec<PathBuf> = Vec::new();
    for (_, other_shell) in &others {
        let ws = &other_shell.read(cx).workspace;
        for pane_id in ws.pane_ids() {
            if let Some(pane) = ws.pane(pane_id) {
                for tab in pane.tabs() {
                    collected_paths.push(tab.path().to_path_buf());
                }
            }
        }
    }

    target_shell.update(cx, |shell, cx| {
        let active_pane = shell.workspace.active_pane_id();
        for dir in collected_paths {
            shell.workspace.open_new_tab(active_pane, dir);
        }
        shell.reload_pane_and_watch(active_pane, cx);
    });

    for (handle, _) in others {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }

    cx.update_global::<WindowRegistry, _>(|reg, _| {
        reg.entries.retain(|e| e.handle.window_id() == target_window);
    });
}
