//! Editable Address Bar (`Ctrl+L` / `Alt+D` or clicking empty space in the breadcrumb strip):
//! - Path autocomplete dropdown for subdirectories (`Tab` to accept, `Up`/`Down` to select, `Enter` to navigate)
//! - Environment variable expansion (`%APPDATA%`, `%USERPROFILE%`, etc.), `~` home expansion,
//!   UNC paths, drive roots (`C:` -> `C:\`), relative paths, virtual locations, and archives
//! - Quick shell commands (`cmd`, `wt`, `powershell`/`pwsh`, `explorer`)

use std::path::{Path, PathBuf};
use std::process::Command;

use fe_core::{PaneId, VirtualLocation};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::ExplorerShell;

const MAX_SUGGESTIONS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellShortcut {
    Cmd,
    Wt,
    PowerShell,
    Explorer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddressCommand {
    Empty,
    Shell(ShellShortcut),
    Navigate(PathBuf),
    OpenFile(PathBuf),
    NotFound(String),
}

pub(crate) struct AddressBarState {
    pub(crate) pane_id: PaneId,
    pub(crate) input: Entity<InputState>,
    pub(crate) suggestions: Vec<PathBuf>,
    pub(crate) selected_suggestion: Option<usize>,
    pub(crate) _sub: Subscription,
}

/// Expand `%VAR%` environment variables in `input` using the current process environment.
pub(crate) fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    out.push_str(&val);
                    rest = &after_start[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(var_name);
            out.push('%');
            rest = &after_start[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Expand leading `~`, `~/...`, or `~\...` to the user's home directory.
pub(crate) fn expand_tilde(input: &str) -> String {
    let Some(home) = user_home_dir() else {
        return input.to_string();
    };
    if input == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = input.strip_prefix("~/").or_else(|| input.strip_prefix(r"~\")) {
        let mut p = home;
        if !rest.is_empty() {
            p.push(rest.replace('/', r"\"));
        }
        return p.to_string_lossy().into_owned();
    }
    input.to_string()
}

fn normalize_drive_root(input: &str) -> String {
    let b = input.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return format!(r"{}\", input);
    }
    input.to_string()
}

fn expand_path_text(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let env_expanded = expand_env_vars(trimmed);
    let tilde_expanded = expand_tilde(&env_expanded);
    normalize_drive_root(&tilde_expanded)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Parses a `file://` URL (`file:///C:/foo`, `file://localhost/C:/foo`, `file://server/share`)
/// into a Windows `PathBuf`.
pub(crate) fn parse_file_url(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.len() < 7 || !trimmed[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &trimmed[7..];
    let rest = rest.split(['#', '?']).next().unwrap_or(rest);
    let decoded = percent_decode(rest);

    let win_path = if let Some(after_slash) = decoded.strip_prefix('/') {
        // file:///C:/Users/foo -> C:\Users\foo
        let normalized = after_slash.replace('/', r"\");
        normalize_drive_root(&normalized)
    } else if decoded.len() >= 10 && decoded[..10].eq_ignore_ascii_case("localhost/") {
        // file://localhost/C:/Users/foo -> C:\Users\foo
        let after = decoded[10..].trim_start_matches('/');
        let normalized = after.replace('/', r"\");
        normalize_drive_root(&normalized)
    } else if decoded.len() >= 2
        && decoded.as_bytes()[0].is_ascii_alphabetic()
        && decoded.as_bytes()[1] == b':'
    {
        // file://C:/Users/foo (non-standard but common)
        normalize_drive_root(&decoded.replace('/', r"\"))
    } else if !decoded.is_empty() {
        // file://server/share/path -> \\server\share\path
        format!(r"\\{}", decoded.replace('/', r"\"))
    } else {
        return None;
    };

    if win_path.is_empty() {
        None
    } else {
        Some(PathBuf::from(win_path))
    }
}

fn parse_virtual_shortcut(lower: &str) -> Option<VirtualLocation> {
    match lower {
        "home" | "shell:home" | "shell:mycomputerfolder" => Some(VirtualLocation::Home),
        "quick access" | "quickaccess" | "shell:quickaccess" => {
            Some(VirtualLocation::QuickAccess)
        }
        "favorites" | "favourites" | "shell:favorites" => Some(VirtualLocation::Favorites),
        "recent" | "shell:recent" => Some(VirtualLocation::Recent),
        "frequent" | "shell:frequent" => Some(VirtualLocation::Frequent),
        "recycle bin" | "recyclebin" | "trash" | "shell:recyclebinfolder" => {
            Some(VirtualLocation::RecycleBin)
        }
        _ => None,
    }
}

pub(crate) fn parse_address_input(raw: &str, current_dir: &Path) -> AddressCommand {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return AddressCommand::Empty;
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "cmd" | "cmd.exe" => return AddressCommand::Shell(ShellShortcut::Cmd),
        "wt" | "wt.exe" => return AddressCommand::Shell(ShellShortcut::Wt),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => {
            return AddressCommand::Shell(ShellShortcut::PowerShell);
        }
        "explorer" | "explorer ." | "explorer.exe" => {
            return AddressCommand::Shell(ShellShortcut::Explorer);
        }
        _ => {}
    }

    if let Some(virt) = parse_virtual_shortcut(&lower) {
        return AddressCommand::Navigate(virt.path());
    }

    let expanded = if let Some(from_url) = parse_file_url(trimmed) {
        from_url.to_string_lossy().into_owned()
    } else {
        expand_path_text(trimmed)
    };
    if let Some(virt) = VirtualLocation::from_path(Path::new(&expanded)) {
        return AddressCommand::Navigate(virt.path());
    }

    let candidate = PathBuf::from(&expanded);
    let resolved = if candidate.is_absolute() || expanded.starts_with(r"\\") {
        candidate
    } else if VirtualLocation::from_path(current_dir).is_none()
        && crate::archive_view::split(current_dir).is_none()
    {
        current_dir.join(&candidate)
    } else {
        candidate
    };

    if crate::archive_view::split(&resolved).is_some() {
        return AddressCommand::Navigate(resolved);
    }

    if resolved.is_dir() {
        return AddressCommand::Navigate(resolved);
    }

    if resolved.is_file() {
        if crate::archive_view::is_browsable(&resolved)
            && !crate::archive_view::runs_as_program(&resolved)
        {
            return AddressCommand::Navigate(resolved);
        }
        return AddressCommand::OpenFile(resolved);
    }

    AddressCommand::NotFound(expanded)
}

/// Returns up to `MAX_SUGGESTIONS` matching subdirectories for live address-bar autocomplete.
pub(crate) fn autocomplete_dirs(raw: &str, current_dir: &Path) -> Vec<PathBuf> {
    let expanded = expand_path_text(raw);
    if expanded.is_empty() {
        return Vec::new();
    }

    // Avoid blocking network enumeration on incomplete UNC roots like `\\` or `\\server`.
    if let Some(rest) = expanded.strip_prefix(r"\\") {
        if !rest.contains('\\') {
            return Vec::new();
        }
    }

    let ends_with_sep = expanded.ends_with('\\') || expanded.ends_with('/');
    let (search_dir, prefix) = if ends_with_sep {
        let p = PathBuf::from(&expanded);
        let dir = if p.is_absolute() || expanded.starts_with(r"\\") {
            p
        } else {
            current_dir.join(p)
        };
        (dir, String::new())
    } else {
        let p = PathBuf::from(&expanded);
        let full = if p.is_absolute() || expanded.starts_with(r"\\") {
            p
        } else if VirtualLocation::from_path(current_dir).is_none() {
            current_dir.join(p)
        } else {
            p
        };
        let Some(parent) = full.parent() else {
            return Vec::new();
        };
        if parent.as_os_str().is_empty() {
            return Vec::new();
        }
        let prefix = full
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        (parent.to_path_buf(), prefix)
    };

    let Ok(rd) = std::fs::read_dir(&search_dir) else {
        return Vec::new();
    };

    let mut matches: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
        .filter(|e| {
            if prefix.is_empty() {
                return true;
            }
            e.file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(&prefix)
        })
        .map(|e| e.path())
        .collect();

    matches.sort_by(|a, b| {
        a.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
            .cmp(
                &b.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_lowercase(),
            )
    });
    matches.truncate(MAX_SUGGESTIONS);
    matches
}

fn clean_win_dir(dir: &Path) -> String {
    let dir_str = dir.to_string_lossy();
    dir_str
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| dir_str.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| dir_str.into_owned())
}

fn launch_shell_shortcut(shortcut: ShellShortcut, current_dir: &Path) -> anyhow::Result<()> {
    let target_dir = if VirtualLocation::from_path(current_dir).is_some()
        || crate::archive_view::split(current_dir).is_some()
        || !current_dir.is_dir()
    {
        user_home_dir().unwrap_or_else(|| PathBuf::from(r"C:\"))
    } else {
        current_dir.to_path_buf()
    };
    let clean = clean_win_dir(&target_dir);

    match shortcut {
        ShellShortcut::Cmd => {
            Command::new("cmd.exe")
                .args(["/k", "cd", "/d", &clean])
                .current_dir(&clean)
                .spawn()?;
        }
        ShellShortcut::Wt => {
            if Command::new("wt.exe").args(["-d", &clean]).spawn().is_err() {
                fe_win::open_in_terminal(&target_dir)?;
            }
        }
        ShellShortcut::PowerShell => {
            if Command::new("pwsh.exe").current_dir(&clean).spawn().is_err() {
                Command::new("powershell.exe").current_dir(&clean).spawn()?;
            }
        }
        ShellShortcut::Explorer => {
            Command::new("explorer.exe").arg(&clean).spawn()?;
        }
    }
    Ok(())
}

impl ExplorerShell {
    pub(crate) fn open_address_bar(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let initial_path = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().path().to_path_buf())
            .unwrap_or_else(|| self.active_dir());
        let initial_text = if let Some(virt) = VirtualLocation::from_path(&initial_path) {
            virt.label().to_string()
        } else {
            initial_path.to_string_lossy().into_owned()
        };
        let sel_len = initial_text.len();

        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"Enter path, %ENV%, ~, or command (cmd, wt, powershell)…")
                .default_value(initial_text)
        });
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..sel_len, cx);
        });
        let input_for_defer = input.clone();
        window.defer(cx, move |window, cx| {
            input_for_defer.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(0..sel_len, cx);
            });
        });

        let sub = cx.subscribe_in(&input, window, |this, state, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::Change => {
                    let raw = state.read(cx).value().to_string();
                    let cur = this.active_dir();
                    let next_suggestions = autocomplete_dirs(&raw, &cur);
                    if let Some(bar) = this.address_bar.as_mut() {
                        bar.suggestions = next_suggestions;
                        bar.selected_suggestion = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.commit_address_bar(window, cx);
                }
                InputEvent::Blur => {
                    this.address_bar = None;
                    cx.notify();
                }
                InputEvent::Focus => {}
            }
        });

        self.address_bar = Some(AddressBarState {
            pane_id,
            input,
            suggestions: Vec::new(),
            selected_suggestion: None,
            _sub: sub,
        });
        cx.notify();
    }

    pub(crate) fn cancel_address_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.address_bar.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn commit_address_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bar) = self.address_bar.take() else {
            return;
        };
        let pane_id = bar.pane_id;
        let current_dir = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().path().to_path_buf())
            .unwrap_or_else(|| self.active_dir());

        // If the user highlighted a suggestion with Down/Up, navigate directly to it.
        if let Some(ix) = bar.selected_suggestion {
            if let Some(target) = bar.suggestions.get(ix).cloned() {
                self.navigate_pane(pane_id, target, window, cx);
                window.focus(&self.focus_handle, cx);
                cx.notify();
                return;
            }
        }

        let raw = bar.input.read(cx).value().to_string();
        match parse_address_input(&raw, &current_dir) {
            AddressCommand::Empty => {
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            AddressCommand::Shell(shortcut) => {
                if let Err(err) = launch_shell_shortcut(shortcut, &current_dir) {
                    self.note_dry_run(format!("Command failed: {err}"), cx);
                }
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            AddressCommand::Navigate(target) => {
                let target = if VirtualLocation::from_path(&target) == Some(VirtualLocation::Home) {
                    self.effective_home_path()
                } else {
                    target
                };
                self.navigate_pane(pane_id, target, window, cx);
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            AddressCommand::OpenFile(file_path) => {
                if fe_win::is_disc_image(&file_path) {
                    self.mount_and_open_disc_image(pane_id, file_path, window, cx);
                } else {
                    fe_win::open_path(&file_path);
                }
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            AddressCommand::NotFound(missing) => {
                self.note_dry_run(format!("Path not found: {missing}"), cx);
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn apply_address_suggestion(
        &mut self,
        path: PathBuf,
        navigate_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if navigate_now {
            let pane_id = self
                .address_bar
                .as_ref()
                .map(|b| b.pane_id)
                .unwrap_or_else(|| self.workspace.active_pane_id());
            self.address_bar = None;
            self.navigate_pane(pane_id, path, window, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        let Some(bar) = self.address_bar.as_ref() else {
            return;
        };
        let mut text = path.to_string_lossy().into_owned();
        if !text.ends_with('\\') {
            text.push('\\');
        }
        let end = text.len();
        let input = bar.input.clone();
        input.update(cx, |state, cx| {
            state.set_value(text.clone(), window, cx);
            state.set_selected_range(end..end, cx);
        });
        let cur = self.active_dir();
        let next = autocomplete_dirs(&text, &cur);
        if let Some(bar) = self.address_bar.as_mut() {
            bar.suggestions = next;
            bar.selected_suggestion = None;
        }
        cx.notify();
    }

    pub(crate) fn handle_address_bar_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                cx.stop_propagation();
                self.cancel_address_bar(window, cx);
            }
            "down" => {
                if let Some(bar) = self.address_bar.as_mut() {
                    if !bar.suggestions.is_empty() {
                        cx.stop_propagation();
                        bar.selected_suggestion = Some(match bar.selected_suggestion {
                            None => 0,
                            Some(ix) => (ix + 1) % bar.suggestions.len(),
                        });
                        cx.notify();
                    }
                }
            }
            "up" => {
                if let Some(bar) = self.address_bar.as_mut() {
                    if !bar.suggestions.is_empty() {
                        cx.stop_propagation();
                        let len = bar.suggestions.len();
                        bar.selected_suggestion = Some(match bar.selected_suggestion {
                            None | Some(0) => len - 1,
                            Some(ix) => ix - 1,
                        });
                        cx.notify();
                    }
                }
            }
            "tab" => {
                let target = self.address_bar.as_ref().and_then(|bar| {
                    let ix = bar.selected_suggestion.unwrap_or(0);
                    bar.suggestions.get(ix).cloned()
                });
                if let Some(path) = target {
                    cx.stop_propagation();
                    self.apply_address_suggestion(path, false, window, cx);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn render_address_bar_input(
        &self,
        pane_id: PaneId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bar = self.address_bar.as_ref()?;
        if bar.pane_id != pane_id {
            return None;
        }
        let input = bar.input.clone();
        let suggestions = bar.suggestions.clone();
        let selected_ix = bar.selected_suggestion;

        Some(
            div()
                .relative()
                .w_full()
                .h(px(26.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .bg(cx.theme().background)
                .border_b_1()
                .border_color(cx.theme().border)
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    this.handle_address_bar_key_down(ev, window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&input).xsmall().cleanable(false)),
                )
                .when(!suggestions.is_empty(), |el| {
                    el.child(
                        deferred(
                            v_flex()
                                .id("address-bar-suggestions")
                                .absolute()
                                .top(px(26.0))
                                .left(px(8.0))
                                .right(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(cx.theme().border)
                                .shadow_md()
                                .children(suggestions.into_iter().enumerate().map(|(ix, path)| {
                                    let is_selected = selected_ix == Some(ix);
                                    let label = path.to_string_lossy().into_owned();
                                    let click_path = path.clone();
                                    h_flex()
                                        .id(("addr-sug", ix))
                                        .w_full()
                                        .h(px(24.0))
                                        .px(px(8.0))
                                        .gap(px(6.0))
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(cx.theme().popover_foreground)
                                        .when(is_selected, |row| row.bg(cx.theme().list_hover))
                                        .hover(|style| style.bg(cx.theme().list_hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.apply_address_suggestion(
                                                    click_path.clone(),
                                                    true,
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child(
                                            Icon::new(IconName::Folder)
                                                .size(px(13.0))
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().child(label))
                                })),
                        )
                        .with_priority(10),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AddressCommand, ShellShortcut, autocomplete_dirs, expand_env_vars, expand_tilde,
        parse_address_input, user_home_dir,
    };
    use fe_core::VirtualLocation;
    use std::path::Path;

    #[test]
    fn expands_env_vars_and_preserves_unknown() {
        let expanded = expand_env_vars("%SYSTEMROOT%\\System32");
        assert!(
            !expanded.contains("%SYSTEMROOT%"),
            "expected SYSTEMROOT to expand, got: {expanded}"
        );
        assert!(expanded.ends_with("\\System32"));
        assert_eq!(expand_env_vars("%NO_SUCH_FE_VAR_12345%"), "%NO_SUCH_FE_VAR_12345%");
    }

    #[test]
    fn expands_tilde_to_home() {
        if let Some(home) = user_home_dir() {
            assert_eq!(expand_tilde("~"), home.to_string_lossy());
            assert_eq!(
                expand_tilde("~/Desktop"),
                home.join("Desktop").to_string_lossy()
            );
        }
    }

    #[test]
    fn parses_shell_shortcuts_and_virtual_locations() {
        let cwd = Path::new(r"C:\");
        assert_eq!(parse_address_input("cmd", cwd), AddressCommand::Shell(ShellShortcut::Cmd));
        assert_eq!(parse_address_input("WT", cwd), AddressCommand::Shell(ShellShortcut::Wt));
        assert_eq!(
            parse_address_input("powershell", cwd),
            AddressCommand::Shell(ShellShortcut::PowerShell)
        );
        assert_eq!(
            parse_address_input("explorer", cwd),
            AddressCommand::Shell(ShellShortcut::Explorer)
        );
        assert_eq!(
            parse_address_input("home", cwd),
            AddressCommand::Navigate(VirtualLocation::Home.path())
        );
    }

    #[test]
    fn parses_quoted_drive_and_existing_dir() {
        let dir = std::env::temp_dir();
        let quoted = format!("\"{}\"", dir.to_string_lossy());
        assert_eq!(
            parse_address_input(&quoted, Path::new(r"C:\")),
            AddressCommand::Navigate(dir)
        );
    }

    #[test]
    fn autocompletes_matching_subdirectories() {
        let root = std::env::temp_dir().join(format!("fe-addr-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Alpha")).unwrap();
        std::fs::create_dir_all(root.join("Alpine")).unwrap();
        std::fs::create_dir_all(root.join("Beta")).unwrap();
        std::fs::write(root.join("AlphaFile.txt"), b"hi").unwrap();

        let query = format!("{}\\alp", root.to_string_lossy());
        let results = autocomplete_dirs(&query, &root);
        let names: Vec<String> = results
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, vec!["Alpha", "Alpine"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
