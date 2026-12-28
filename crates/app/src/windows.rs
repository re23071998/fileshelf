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
                "Fileshelf".to_string()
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
    let hwnd = handle
        .update(cx, |_, window, _| {
            window.activate_window();
            crate::picker::hwnd_of(window)
        })
        .unwrap_or(0);
    if hwnd != 0 {
        std::thread::spawn(move || fe_win::window::bring_to_front(hwnd));
    }
}

/// Deduplicated list of filesystem directories currently open in explorer windows (for picker tabs).
pub(crate) fn open_folders(cx: &App) -> Vec<PathBuf> {
    let Some(reg) = cx.try_global::<WindowRegistry>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in &reg.entries {
        if let Some(shell) = entry.shell.upgrade() {
            let s = shell.read(cx);
            if s.picker.is_some() {
                continue;
            }
            for pane_id in s.workspace.pane_ids() {
                if let Some(pane) = s.workspace.pane(pane_id) {
                    for tab in pane.tabs() {
                        let p = tab.path();
                        if fe_core::VirtualLocation::from_path(p).is_none()
                            && p.is_dir()
                            && !out
                                .iter()
                                .any(|o: &PathBuf| o.as_os_str().eq_ignore_ascii_case(p.as_os_str()))
                        {
                            out.push(p.to_path_buf());
                        }
                    }
                }
            }
        }
    }
    out
}

/// Live on-screen client rect in physical screen pixels `(left, top, right, bottom)` plus the
/// window's GPUI scale factor. Uses Win32 `GetClientRect` + `ClientToScreen` so maximized and
/// multi-DPI windows report their real on-screen client geometry rather than restored
/// `WindowBounds`.
fn window_client_rect_and_scale(
    handle: AnyWindowHandle,
    shell: &Entity<ExplorerShell>,
    cx: &mut App,
) -> Option<((i32, i32, i32, i32), f32)> {
    let cached_hwnd = shell.read(cx).window_hwnd;
    let (hwnd, scale) = handle
        .update(cx, |_, window, _| {
            let h = if cached_hwnd != 0 {
                cached_hwnd
            } else {
                crate::picker::hwnd_of(window)
            };
            (h, window.scale_factor())
        })
        .ok()?;
    let rect = fe_win::client_rect_screen(hwnd)?;
    Some((rect, scale.max(0.5)))
}

/// Find another open `ExplorerShell` window whose live client area contains physical screen point
/// `screen_px`.
pub(crate) fn find_window_at(
    screen_px: (i32, i32),
    exclude: WindowId,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<ExplorerShell>)> {
    let (sx, sy) = screen_px;
    let candidates: Vec<(AnyWindowHandle, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .rev()
                .filter(|e| e.handle.window_id() != exclude)
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle, s)))
                .collect()
        })
        .unwrap_or_default();

    for (handle, shell) in candidates {
        let Some(((left, top, right, bottom), _)) =
            window_client_rect_and_scale(handle, &shell, cx)
        else {
            continue;
        };
        if sx >= left && sx < right && sy >= top && sy < bottom {
            return Some((handle, shell));
        }
    }
    None
}

/// Compute the exact tab insertion slot (`0..=tab_count`) for `local_pos` inside `shell`'s
/// `pane_id` tab bar using recorded per-tab bounds.
fn compute_tab_slot(
    shell: &ExplorerShell,
    pane_id: fe_core::PaneId,
    local_pos: Point<Pixels>,
) -> usize {
    let tab_count = shell
        .workspace
        .pane(pane_id)
        .map(|p| p.tabs().len())
        .unwrap_or(0);
    let Some(bounds_cell) = shell.pane_tab_bounds.get(&pane_id) else {
        return tab_count;
    };
    let mut tabs: Vec<(usize, Bounds<Pixels>)> = bounds_cell.borrow().clone();
    tabs.sort_by_key(|(ix, _)| *ix);
    for (ix, b) in tabs {
        let mid_x = b.left() + b.size.width * 0.5;
        if local_pos.x < mid_x {
            return ix;
        }
    }
    tab_count
}

/// Find an open `ExplorerShell` window whose **tab bar** contains physical screen point
/// `screen_px`, along with the exact insertion slot (`0..=tab_count`). Pass `exclude: Some(win_id)`
/// to skip a window (e.g. when called from inside that window's entity update).
pub(crate) fn find_tab_drop_slot_at(
    screen_px: (i32, i32),
    exclude: Option<WindowId>,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<ExplorerShell>, fe_core::PaneId, usize)> {
    let (sx, sy) = screen_px;
    let candidates: Vec<(AnyWindowHandle, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .rev()
                .filter(|e| exclude.is_none_or(|ex| e.handle.window_id() != ex))
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle, s)))
                .collect()
        })
        .unwrap_or_default();

    for (handle, shell) in candidates {
        let Some(((left, top, right, bottom), scale)) =
            window_client_rect_and_scale(handle, &shell, cx)
        else {
            continue;
        };
        if sx < left || sx >= right || sy < top || sy >= bottom {
            continue;
        }
        let local = point(
            px((sx - left) as f32 / scale),
            px((sy - top) as f32 / scale),
        );
        let hit = {
            let s = shell.read(cx);
            s.pane_tab_bar_bounds
                .iter()
                .find_map(|(&pid, b)| b.get().contains(&local).then_some(pid))
                .map(|pid| (pid, compute_tab_slot(s, pid, local)))
        };
        if let Some((pane_id, slot)) = hit {
            return Some((handle, shell, pane_id, slot));
        }
    }
    None
}

/// Update the live between-tabs drop arrow across open explorer windows (or clear all when `None`),
/// optionally skipping `exclude` to avoid GPUI double-lease panics when called inside an entity
/// update.
pub(crate) fn set_tab_drop_indicator(
    target: Option<(WindowId, fe_core::PaneId, usize)>,
    exclude: Option<WindowId>,
    cx: &mut App,
) {
    let entries: Vec<(WindowId, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter(|e| exclude.is_none_or(|ex| e.handle.window_id() != ex))
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle.window_id(), s)))
                .collect()
        })
        .unwrap_or_default();

    for (win_id, shell) in entries {
        let want = target.and_then(|(tid, pid, slot)| (tid == win_id).then_some((pid, slot)));
        if shell.read(cx).tab_drop_indicator != want {
            shell.update(cx, |s, cx| {
                s.tab_drop_indicator = want;
                cx.notify();
            });
        }
    }
}

/// Broadcast updated Quick Access customizations to all other open explorer windows
/// so every sidebar stays in sync and no other window overwrites them with stale state.
pub(crate) fn sync_quick_access_custom(
    custom: &std::collections::HashMap<String, fe_core::QuickAccessCustomization>,
    exclude: EntityId,
    cx: &mut App,
) {
    let shells: Vec<Entity<ExplorerShell>> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter_map(|e| e.shell.upgrade())
                .filter(|s| s.entity_id() != exclude)
                .collect()
        })
        .unwrap_or_default();

    for shell in shells {
        if shell.read(cx).quick_access_custom != *custom {
            let cloned = custom.clone();
            shell.update(cx, |s, cx| {
                s.quick_access_custom = cloned;
                s.apply_quick_access_custom_names_to_panes();
                cx.notify();
            });
        }
    }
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

/// Sync updated folder view settings to every open `ExplorerShell` window other than `origin`.
pub(crate) fn sync_other_windows_views(
    origin: EntityId,
    target_path: &std::path::Path,
    scope: fe_core::FolderViewUpdateScope,
    cx: &mut App,
) {
    let others: Vec<Entity<ExplorerShell>> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter_map(|e| e.shell.upgrade())
                .filter(|shell| shell.entity_id() != origin)
                .collect()
        })
        .unwrap_or_default();

    for other in others {
        other.update(cx, |shell, cx| {
            shell.apply_view_settings_update(target_path, scope, cx);
        });
    }
}

/// Snapshot all currently open `ExplorerShell` windows for `session.json`.
pub(crate) fn snapshot_all_windows(cx: &mut App) -> fe_core::SessionState {
    let entries: Vec<(AnyWindowHandle, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle, s)))
                .collect()
        })
        .unwrap_or_default();

    let mut windows = Vec::with_capacity(entries.len());
    for (handle, shell) in entries {
        let bounds = handle
            .update(cx, |_, window, _| {
                crate::settings::window_bounds_to_saved(window.window_bounds())
            })
            .ok();
        let (root, active_pane_index) = shell.read(cx).workspace.export_split_snapshot();
        windows.push(fe_core::SavedWindow {
            bounds,
            root,
            active_pane_index,
        });
    }
    fe_core::SessionState {
        version: fe_core::SESSION_SCHEMA_VERSION,
        windows,
    }
}

/// Snapshot open windows from `on_window_should_close` without re-entering the closing window.
pub(crate) fn snapshot_for_closing_window(
    closing_win_id: WindowId,
    closing_bounds: WindowBounds,
    cx: &mut App,
) -> fe_core::SessionState {
    let entries: Vec<(AnyWindowHandle, Entity<ExplorerShell>)> = cx
        .try_global::<WindowRegistry>()
        .map(|reg| {
            reg.entries
                .iter()
                .filter_map(|e| e.shell.upgrade().map(|s| (e.handle, s)))
                .collect()
        })
        .unwrap_or_default();

    // Flush the closing window's latest panel sizes/states into settings.json as well.
    if let Some((_, closing_shell)) = entries
        .iter()
        .find(|(h, _)| h.window_id() == closing_win_id)
    {
        let snapshot = closing_shell.read(cx).collect_app_settings(cx);
        crate::settings::update_app_settings(cx, |s| *s = snapshot);
    }

    let is_last_window = entries
        .iter()
        .filter(|(h, _)| h.window_id() != closing_win_id)
        .count()
        == 0;

    let mut windows = Vec::new();
    for (handle, shell) in entries {
        let is_closing = handle.window_id() == closing_win_id;
        if is_closing && !is_last_window {
            continue;
        }
        let bounds = if is_closing {
            Some(crate::settings::window_bounds_to_saved(closing_bounds))
        } else {
            handle
                .update(cx, |_, window, _| {
                    crate::settings::window_bounds_to_saved(window.window_bounds())
                })
                .ok()
        };
        let (root, active_pane_index) = shell.read(cx).workspace.export_split_snapshot();
        windows.push(fe_core::SavedWindow {
            bounds,
            root,
            active_pane_index,
        });
    }
    fe_core::SessionState {
        version: fe_core::SESSION_SCHEMA_VERSION,
        windows,
    }
}

/// Finds the live `ExplorerShell` window matching `hwnd`, navigates/selects `target` in its
/// active pane, and brings the window to the front. Returns `true` if a matching window was found.
pub(crate) fn select_in_window_by_hwnd(hwnd: isize, target: PathBuf, cx: &mut App) -> bool {
    if hwnd == 0 {
        return false;
    }
    let found = cx.try_global::<WindowRegistry>().and_then(|reg| {
        reg.entries.iter().find_map(|e| {
            let shell = e.shell.upgrade()?;
            let s = shell.read(cx);
            (s.picker.is_none() && s.window_hwnd == hwnd).then_some((e.handle, shell))
        })
    });
    let Some((handle, shell)) = found else {
        return false;
    };
    let parent = target.parent().map(std::path::Path::to_path_buf);
    shell.update(cx, |s, cx| {
        let pane_id = s.workspace.active_pane_id();
        let mut navigated = false;
        if let Some(pane) = s.workspace.pane_mut(pane_id) {
            if let Some(ref parent_dir) = parent {
                if !pane
                    .active_tab()
                    .path()
                    .as_os_str()
                    .eq_ignore_ascii_case(parent_dir.as_os_str())
                {
                    pane.active_tab_mut().navigate(parent_dir.clone());
                    navigated = true;
                }
            }
            pane.active_tab_mut().select_all(&[target]);
        }
        if navigated {
            s.reload_pane_and_watch(pane_id, cx);
        } else {
            cx.notify();
        }
    });
    activate_window(handle, cx);
    true
}
