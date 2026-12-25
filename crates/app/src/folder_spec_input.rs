//! Zed-style native GPUI multi-line text input with inline `TextRun` syntax coloring,
//! auto-closing braces, and `Shift+Enter` newline support for the New Folder dialog.

use std::ops::Range;

use fe_core::{
    FolderTokenKind, build_folder_tree, format_folder_tree_spec, is_folder_structure_spec,
    tokenize_folder_spec,
};
use fe_win::{clipboard, fileops, sta};
use gpui_kit::component::{
    ActiveTheme,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

#[derive(Clone, Debug)]
pub enum FolderSpecInputEvent {
    Change,
    Submit,
}

pub struct FolderSpecInput {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    allow_structure: bool,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    is_selecting: bool,
    scroll_x: Pixels,
    scroll_y: Pixels,
    last_lines: Vec<ShapedLine>,
    last_line_ranges: Vec<Range<usize>>,
    last_bounds: Option<Bounds<Pixels>>,
    line_height: Pixels,
    context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    cursor_visible: bool,
    blink_epoch: u64,
    _blink_task: Option<Task<()>>,
}

impl EventEmitter<FolderSpecInputEvent> for FolderSpecInput {}

impl Focusable for FolderSpecInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FolderSpecInput {
    pub fn new(
        placeholder: impl Into<SharedString>,
        initial_value: impl Into<String>,
        allow_structure: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let content = initial_value.into();
        let len = content.len();
        Self {
            focus_handle: cx.focus_handle(),
            content,
            placeholder: placeholder.into(),
            allow_structure,
            selected_range: 0..len,
            selection_reversed: false,
            marked_range: None,
            is_selecting: false,
            scroll_x: px(0.0),
            scroll_y: px(0.0),
            last_lines: Vec::new(),
            last_line_ranges: Vec::new(),
            last_bounds: None,
            line_height: px(20.0),
            context_menu: None,
            cursor_visible: true,
            blink_epoch: 0,
            _blink_task: None,
        }
    }

    pub fn value(&self) -> &str {
        &self.content
    }

    pub fn set_value(&mut self, value: String, cx: &mut Context<Self>) {
        let len = value.len();
        self.content = value;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.emit(FolderSpecInputEvent::Change);
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
        cx.notify();
    }

    pub fn copy(&self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn cut(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.copy(cx);
            self.delete_selection(cx);
        }
    }

    pub fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let start = self.selected_range.start;
            self.content.replace_range(self.selected_range.clone(), "");
            self.selected_range = start..start;
            self.selection_reversed = false;
            cx.emit(FolderSpecInputEvent::Change);
            cx.notify();
        }
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn reset_cursor_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self.blink_epoch = self.blink_epoch.wrapping_add(1);
        let epoch = self.blink_epoch;
        self._blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(530))
                    .await;
                let keep_going = this
                    .update(cx, |input, cx| {
                        if input.blink_epoch != epoch {
                            return false;
                        }
                        input.cursor_visible = !input.cursor_visible;
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let clamped = self.clamp_boundary(offset);
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        if self._blink_task.is_some() {
            self.reset_cursor_blink(cx);
        }
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = self.clamp_boundary(offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn clamp_boundary(&self, offset: usize) -> usize {
        let mut o = offset.min(self.content.len());
        while o > 0 && !self.content.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    fn prev_boundary(&self, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        let mut o = offset.min(self.content.len()) - 1;
        while o > 0 && !self.content.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    fn next_boundary(&self, offset: usize) -> usize {
        if offset >= self.content.len() {
            return self.content.len();
        }
        let mut o = offset + 1;
        while o < self.content.len() && !self.content.is_char_boundary(o) {
            o += 1;
        }
        o
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn line_col_for_offset(&self, offset: usize) -> (usize, usize) {
        let offset = self.clamp_boundary(offset);
        let mut line_idx = 0;
        let mut line_start = 0;
        for (i, ch) in self.content[..offset].char_indices() {
            if ch == '\n' {
                line_idx += 1;
                line_start = i + 1;
            }
        }
        (line_idx, offset - line_start)
    }

    fn offset_for_point(&self, point: Point<Pixels>) -> usize {
        let Some(bounds) = self.last_bounds else {
            return self.content.len();
        };
        if self.last_lines.is_empty() || self.last_line_ranges.is_empty() {
            return 0;
        }
        let rel_y = (point.y - bounds.origin.y + self.scroll_y).max(px(0.0));
        let line_idx = ((rel_y / self.line_height) as usize).min(self.last_lines.len() - 1);
        let rel_x = (point.x - bounds.origin.x + self.scroll_x).max(px(0.0));
        let col = self.last_lines[line_idx].closest_index_for_x(rel_x);
        let range = &self.last_line_ranges[line_idx];
        (range.start + col).min(range.end)
    }

    fn on_scroll_wheel(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let delta = ev.delta.pixel_delta(self.line_height);
        if ev.modifiers.shift {
            self.scroll_x = (self.scroll_x - delta.y - delta.x).max(px(0.0));
        } else {
            self.scroll_x = (self.scroll_x - delta.x).max(px(0.0));
            self.scroll_y = (self.scroll_y - delta.y).max(px(0.0));
        }
        cx.notify();
    }

    fn insert_text_with_autobraces(&mut self, range: Range<usize>, raw_text: &str, cx: &mut Context<Self>) {
        if self._blink_task.is_some() {
            self.reset_cursor_blink(cx);
        }
        let text = if self.allow_structure {
            raw_text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            raw_text.replace(['\r', '\n'], "")
        };

        if self.allow_structure && text == "{" {
            // Wrap selection in `{...}` or insert `{}` with cursor inside.
            if !range.is_empty() {
                let selected = self.content[range.clone()].to_string();
                let replacement = format!("{{{selected}}}");
                let sel_start = range.start + 1;
                let sel_end = sel_start + selected.len();
                self.content.replace_range(range, &replacement);
                self.selected_range = sel_start..sel_end;
                self.selection_reversed = false;
            } else {
                let pos = range.start;
                self.content.replace_range(pos..pos, "{}");
                self.selected_range = (pos + 1)..(pos + 1);
                self.selection_reversed = false;
            }
            self.marked_range = None;
            cx.emit(FolderSpecInputEvent::Change);
            cx.notify();
            return;
        }

        if self.allow_structure && text == "}" && range.is_empty() {
            let pos = range.start;
            if self.content.as_bytes().get(pos) == Some(&b'}') {
                let opens = self.content.bytes().filter(|&b| b == b'{').count();
                let closes = self.content.bytes().filter(|&b| b == b'}').count();
                if opens <= closes {
                    self.selected_range = (pos + 1)..(pos + 1);
                    self.selection_reversed = false;
                    self.marked_range = None;
                    cx.notify();
                    return;
                }
            }
        }

        let new_cursor = range.start + text.len();
        self.content.replace_range(range, &text);
        self.selected_range = new_cursor..new_cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.emit(FolderSpecInputEvent::Change);
        cx.notify();
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let start = self.selected_range.start;
            self.content.replace_range(self.selected_range.clone(), "");
            self.selected_range = start..start;
            self.selection_reversed = false;
            cx.emit(FolderSpecInputEvent::Change);
            cx.notify();
            return;
        }
        let pos = self.selected_range.start;
        if pos == 0 {
            return;
        }
        let prev = self.prev_boundary(pos);
        // Pair-delete `{}` when backspacing the `{` directly before `}`.
        if self.allow_structure
            && self.content.as_bytes().get(prev) == Some(&b'{')
            && self.content.as_bytes().get(pos) == Some(&b'}')
        {
            self.content.replace_range(prev..(pos + 1), "");
        } else {
            self.content.replace_range(prev..pos, "");
        }
        self.selected_range = prev..prev;
        self.selection_reversed = false;
        cx.emit(FolderSpecInputEvent::Change);
        cx.notify();
    }

    fn delete_forward(&mut self, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let start = self.selected_range.start;
            self.content.replace_range(self.selected_range.clone(), "");
            self.selected_range = start..start;
            self.selection_reversed = false;
            cx.emit(FolderSpecInputEvent::Change);
            cx.notify();
            return;
        }
        let pos = self.selected_range.end;
        if pos >= self.content.len() {
            return;
        }
        let next = self.next_boundary(pos);
        self.content.replace_range(pos..next, "");
        self.selected_range = pos..pos;
        self.selection_reversed = false;
        cx.emit(FolderSpecInputEvent::Change);
        cx.notify();
    }

    fn move_vertical(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if self.last_line_ranges.is_empty() {
            return;
        }
        let cur = self.cursor_offset();
        let (line_idx, col) = self.line_col_for_offset(cur);
        let target_line = (line_idx as isize + delta)
            .clamp(0, (self.last_line_ranges.len() - 1) as isize) as usize;
        let target_range = &self.last_line_ranges[target_line];
        let target_offset = self.clamp_boundary((target_range.start + col).min(target_range.end));
        if extend {
            self.select_to(target_offset, cx);
        } else {
            self.move_to(target_offset, cx);
        }
    }

    fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.allow_structure && clipboard::has_files() {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            sta::run_clipboard(move |owner| {
                let _ = tx.send(clipboard::get_files(owner));
            });
            let fallback_text = cx.read_from_clipboard().and_then(|item| item.text());
            let replace_range = self.selected_range.clone();
            cx.spawn_in(window, async move |this, cx| {
                let spec = cx
                    .background_executor()
                    .spawn(async move {
                        let Ok(Ok(Some((paths, _)))) = rx.recv() else {
                            return None;
                        };
                        let dirs: Vec<_> = paths.into_iter().filter(|p| p.is_dir()).collect();
                        if dirs.is_empty() {
                            return None;
                        }
                        let rel_paths = fileops::snapshot_folder_structure(&dirs).ok()?;
                        if rel_paths.is_empty() {
                            return None;
                        }
                        let tree = build_folder_tree(&rel_paths);
                        Some(format_folder_tree_spec(&tree))
                    })
                    .await;

                let _ = this.update(cx, |input, cx| {
                    let range = if replace_range.end <= input.content.len()
                        && input.content.is_char_boundary(replace_range.start)
                        && input.content.is_char_boundary(replace_range.end)
                    {
                        replace_range
                    } else {
                        input.selected_range.clone()
                    };
                    if let Some(text) = spec {
                        input.insert_text_with_autobraces(range, &text, cx);
                    } else if let Some(text) = fallback_text {
                        input.insert_text_with_autobraces(range, &text, cx);
                    }
                });
            })
            .detach();
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.insert_text_with_autobraces(self.selected_range.clone(), &text, cx);
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        let ctrl = mods.control || mods.platform;

        match key {
            "enter" => {
                if mods.shift {
                    if self.allow_structure {
                        self.insert_text_with_autobraces(self.selected_range.clone(), "\n", cx);
                    }
                } else {
                    cx.emit(FolderSpecInputEvent::Submit);
                }
                cx.stop_propagation();
            }
            "backspace" => {
                self.backspace(cx);
                cx.stop_propagation();
            }
            "delete" => {
                self.delete_forward(cx);
                cx.stop_propagation();
            }
            "left" => {
                if mods.shift {
                    let target = self.prev_boundary(self.cursor_offset());
                    self.select_to(target, cx);
                } else if !self.selected_range.is_empty() {
                    self.move_to(self.selected_range.start, cx);
                } else {
                    let target = self.prev_boundary(self.selected_range.start);
                    self.move_to(target, cx);
                }
                cx.stop_propagation();
            }
            "right" => {
                if mods.shift {
                    let target = self.next_boundary(self.cursor_offset());
                    self.select_to(target, cx);
                } else if !self.selected_range.is_empty() {
                    self.move_to(self.selected_range.end, cx);
                } else {
                    let target = self.next_boundary(self.selected_range.end);
                    self.move_to(target, cx);
                }
                cx.stop_propagation();
            }
            "up" => {
                self.move_vertical(-1, mods.shift, cx);
                cx.stop_propagation();
            }
            "down" => {
                self.move_vertical(1, mods.shift, cx);
                cx.stop_propagation();
            }
            "home" => {
                let (line_idx, _) = self.line_col_for_offset(self.cursor_offset());
                let target = self
                    .last_line_ranges
                    .get(line_idx)
                    .map(|r| r.start)
                    .unwrap_or(0);
                if mods.shift {
                    self.select_to(target, cx);
                } else {
                    self.move_to(target, cx);
                }
                cx.stop_propagation();
            }
            "end" => {
                let (line_idx, _) = self.line_col_for_offset(self.cursor_offset());
                let target = self
                    .last_line_ranges
                    .get(line_idx)
                    .map(|r| r.end)
                    .unwrap_or(self.content.len());
                if mods.shift {
                    self.select_to(target, cx);
                } else {
                    self.move_to(target, cx);
                }
                cx.stop_propagation();
            }
            "a" if ctrl => {
                self.select_all(cx);
                cx.stop_propagation();
            }
            "c" if ctrl => {
                self.copy(cx);
                cx.stop_propagation();
            }
            "x" if ctrl => {
                self.cut(cx);
                cx.stop_propagation();
            }
            "v" if ctrl => {
                self.paste_from_clipboard(window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        if ev.click_count >= 2 {
            self.select_all(cx);
        } else {
            let offset = self.offset_for_point(ev.position);
            if ev.modifiers.shift {
                self.select_to(offset, cx);
            } else {
                self.move_to(offset, cx);
            }
        }
    }

    fn on_right_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        window.focus(&self.focus_handle, cx);
        if self.selected_range.is_empty() {
            let offset = self.offset_for_point(ev.position);
            self.move_to(offset, cx);
        }
        let has_selection = !self.selected_range.is_empty();
        let has_content = !self.content.is_empty();
        let can_paste = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .is_some_and(|t| !t.is_empty())
            || (self.allow_structure && clipboard::has_files());

        let input_cut = cx.weak_entity();
        let input_copy = cx.weak_entity();
        let input_paste = cx.weak_entity();
        let input_del = cx.weak_entity();
        let input_sel = cx.weak_entity();

        let menu = PopupMenu::build(window, cx, move |menu, _window, _cx| {
            menu.item(
                PopupMenuItem::new("Cut")
                    .disabled(!has_selection)
                    .on_click(move |_, window, cx| {
                        let _ = input_cut.update(cx, |this, cx| {
                            this.cut(cx);
                            this.focus(window, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Copy")
                    .disabled(!has_selection)
                    .on_click(move |_, window, cx| {
                        let _ = input_copy.update(cx, |this, cx| {
                            this.copy(cx);
                            this.focus(window, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Paste")
                    .disabled(!can_paste)
                    .on_click(move |_, window, cx| {
                        let _ = input_paste.update(cx, |this, cx| {
                            this.paste_from_clipboard(window, cx);
                            this.focus(window, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Delete")
                    .disabled(!has_selection)
                    .on_click(move |_, window, cx| {
                        let _ = input_del.update(cx, |this, cx| {
                            this.delete_selection(cx);
                            this.focus(window, cx);
                        });
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Select all")
                    .disabled(!has_content)
                    .on_click(move |_, window, cx| {
                        let _ = input_sel.update(cx, |this, cx| {
                            this.select_all(cx);
                            this.focus(window, cx);
                        });
                    }),
            )
        });
        let menu_focus = menu.read(cx).focus_handle(cx);
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.context_menu = None;
            this.focus(window, cx);
            cx.notify();
        });
        window.focus(&menu_focus, cx);
        self.context_menu = Some((menu, ev.position, sub));
        cx.notify();
    }

    fn on_mouse_up(&mut self, _ev: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            let offset = self.offset_for_point(ev.position);
            self.select_to(offset, cx);
        }
    }
}

impl EntityInputHandler for FolderSpecInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        self.insert_text_with_autobraces(range, new_text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.content.replace_range(range.clone(), new_text);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..(range.start + new_text.len()));
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .map(|r| (r.start + range.start)..(r.end + range.start))
            .unwrap_or_else(|| (range.start + new_text.len())..(range.start + new_text.len()));
        self.selection_reversed = false;
        cx.emit(FolderSpecInputEvent::Change);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let (line_idx, col) = self.line_col_for_offset(range.start);
        let line = self.last_lines.get(line_idx)?;
        let start_x = line.x_for_index(col) - self.scroll_x;
        let y = bounds.origin.y + self.line_height * (line_idx as f32) - self.scroll_y;
        Some(Bounds::new(
            point(bounds.origin.x + start_x, y),
            size(px(2.0), self.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let utf8_offset = self.offset_for_point(point);
        Some(self.offset_to_utf16(utf8_offset))
    }
}

impl Render for FolderSpecInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let focused = self.focus_handle.is_focused(window);
        if focused && self.selected_range.is_empty() {
            if self._blink_task.is_none() {
                self.reset_cursor_blink(cx);
            }
        } else if self._blink_task.is_some() || !self.cursor_visible {
            self._blink_task = None;
            self.cursor_visible = true;
        }
        let border_color = if focused { theme.ring } else { theme.input };
        let bg = if theme.is_dark() {
            let fg = theme.secondary.to_rgb();
            let base = theme.background.to_rgb();
            Hsla::from(Rgba {
                r: fg.r * 0.35 + base.r * 0.65,
                g: fg.g * 0.35 + base.g * 0.65,
                b: fg.b * 0.35 + base.b * 0.65,
                a: 1.0,
            })
        } else {
            theme.background
        };

        div()
            .id("folder-spec-input-frame")
            .track_focus(&self.focus_handle)
            .w_full()
            .overflow_hidden()
            .px_2p5()
            .py_1p5()
            .rounded(theme.radius)
            .bg(bg)
            .border_1()
            .border_color(border_color)
            .when(focused, |el| {
                el.shadow(vec![BoxShadow {
                    color: theme.ring.opacity(0.35),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.0),
                    spread_radius: px(3.0),
                    inset: false,
                }])
            })
            .cursor_text()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(FolderSpecTextElement {
                input: cx.entity().clone(),
            })
            .when_some(
                self.context_menu
                    .as_ref()
                    .map(|(menu, pos, _)| (menu.clone(), *pos)),
                |this, (menu, pos)| {
                    this.child(
                        deferred(
                            anchored()
                                .position(pos)
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(Edges::all(px(6.0)))
                                .child(
                                    div()
                                        .id("folder-spec-context-menu-host")
                                        .occlude()
                                        .child(menu),
                                ),
                        )
                        .with_priority(100),
                    )
                },
            )
    }
}

struct FolderSpecTextElement {
    input: Entity<FolderSpecInput>,
}

struct PrepaintState {
    lines: Vec<ShapedLine>,
    line_ranges: Vec<Range<usize>>,
    cursor: Option<PaintQuad>,
    selections: Vec<PaintQuad>,
    line_height: Pixels,
    scroll_x: Pixels,
    scroll_y: Pixels,
}

impl Element for FolderSpecTextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let line_count = self
            .input
            .read(cx)
            .content
            .split('\n')
            .count()
            .clamp(1, 6);
        let line_height = px(20.0);
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (line_height * (line_count as f32)).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let placeholder = input.placeholder.clone();
        let allow_structure = input.allow_structure;
        let selected_range = input.selected_range.clone();
        let cursor_offset = input.cursor_offset();
        let cursor_visible = input.cursor_visible;
        let focused = input.focus_handle.is_focused(window);
        let mut scroll_x = input.scroll_x;
        let mut scroll_y = input.scroll_y;

        let theme = cx.theme().clone();
        let base_style = window.text_style();
        let font_size = px(13.0);
        let line_height = px(20.0);
        let base_font = base_style.font();
        let mut bold_font = base_font.clone();
        bold_font.weight = FontWeight::BOLD;

        let is_dark = theme.is_dark();
        let brace_palette: [Hsla; 4] = if is_dark {
            [
                rgb(0x60a5fa).into(),
                rgb(0xf59e0b).into(),
                rgb(0x34d399).into(),
                rgb(0xc084fc).into(),
            ]
        } else {
            [
                rgb(0x2563eb).into(),
                rgb(0xd97706).into(),
                rgb(0x059669).into(),
                rgb(0x7c3aed).into(),
            ]
        };
        let branch_color: Hsla = if is_dark {
            rgb(0xf472b6).into()
        } else {
            rgb(0xdb2777).into()
        };

        let mut shaped_lines: Vec<ShapedLine> = Vec::new();
        let mut line_ranges: Vec<Range<usize>> = Vec::new();

        if content.is_empty() {
            let run = TextRun {
                len: placeholder.len(),
                font: base_font.clone(),
                color: theme.muted_foreground,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            shaped_lines.push(window.text_system().shape_line(
                placeholder,
                font_size,
                &[run],
                None,
            ));
            line_ranges.push(0..0);
        } else {
            let use_syntax = allow_structure && is_folder_structure_spec(&content);
            // Compute byte ranges for each line.
            let mut start = 0;
            for part in content.split('\n') {
                let end = start + part.len();
                line_ranges.push(start..end);
                start = end + 1;
            }

            if use_syntax {
                let tokens = tokenize_folder_spec(&content);
                let mut per_line_runs: Vec<Vec<TextRun>> = vec![Vec::new(); line_ranges.len()];
                let mut cur_line = 0;

                for tok in tokens {
                    if tok.kind == FolderTokenKind::Newline {
                        cur_line = (cur_line + 1).min(per_line_runs.len().saturating_sub(1));
                        continue;
                    }
                    let (color, bold) = match tok.kind {
                        FolderTokenKind::Name => (theme.foreground, false),
                        FolderTokenKind::Separator | FolderTokenKind::Comma => {
                            (theme.muted_foreground, false)
                        }
                        FolderTokenKind::Branch => (branch_color, true),
                        FolderTokenKind::Brace { depth } => {
                            (brace_palette[depth % brace_palette.len()], true)
                        }
                        FolderTokenKind::UnmatchedBrace | FolderTokenKind::Invalid => {
                            (theme.danger, true)
                        }
                        FolderTokenKind::Newline => unreachable!(),
                    };
                    per_line_runs[cur_line].push(TextRun {
                        len: tok.text.len(),
                        font: if bold {
                            bold_font.clone()
                        } else {
                            base_font.clone()
                        },
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    });
                }

                for (range, runs) in line_ranges.iter().zip(per_line_runs.into_iter()) {
                    let line_str: SharedString = content[range.clone()].to_string().into();
                    shaped_lines.push(window.text_system().shape_line(
                        line_str,
                        font_size,
                        &runs,
                        None,
                    ));
                }
            } else {
                for range in &line_ranges {
                    let slice = &content[range.clone()];
                    let run = TextRun {
                        len: slice.len(),
                        font: base_font.clone(),
                        color: theme.foreground,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    shaped_lines.push(window.text_system().shape_line(
                        slice.to_string().into(),
                        font_size,
                        &[run],
                        None,
                    ));
                }
            }
        }

        // Resolve caret line/col and adjust scroll_x/scroll_y so caret stays inside bounds.
        let (caret_line, caret_col) = if content.is_empty() {
            (0, 0)
        } else {
            let mut l = 0;
            let mut c = 0;
            for (idx, range) in line_ranges.iter().enumerate() {
                if cursor_offset >= range.start && cursor_offset <= range.end {
                    l = idx;
                    c = cursor_offset - range.start;
                    break;
                }
            }
            (l, c)
        };

        let max_line_w = shaped_lines
            .iter()
            .map(|l| l.width)
            .fold(px(0.0), Pixels::max);
        let max_scroll_x = (max_line_w - bounds.size.width + px(8.0)).max(px(0.0));
        let total_h = line_height * (shaped_lines.len() as f32);
        let max_scroll_y = (total_h - bounds.size.height).max(px(0.0));

        if focused {
            if let Some(shaped) = shaped_lines.get(caret_line) {
                let caret_x = if content.is_empty() {
                    px(0.0)
                } else {
                    shaped.x_for_index(caret_col)
                };
                let pad_x = px(8.0);
                if caret_x < scroll_x {
                    scroll_x = caret_x;
                } else if caret_x > scroll_x + bounds.size.width - pad_x {
                    scroll_x = caret_x - bounds.size.width + pad_x;
                }
            }
            let caret_top = line_height * (caret_line as f32);
            let caret_bottom = caret_top + line_height;
            if caret_top < scroll_y {
                scroll_y = caret_top;
            } else if caret_bottom > scroll_y + bounds.size.height {
                scroll_y = caret_bottom - bounds.size.height;
            }
        }
        scroll_x = scroll_x.clamp(px(0.0), max_scroll_x);
        scroll_y = scroll_y.clamp(px(0.0), max_scroll_y);

        // Build selection highlights and caret.
        let mut selections = Vec::new();
        let selection_color = theme.primary.opacity(0.28);
        if !selected_range.is_empty() && !content.is_empty() {
            for (idx, (range, shaped)) in line_ranges.iter().zip(shaped_lines.iter()).enumerate() {
                if selected_range.end <= range.start || selected_range.start > range.end {
                    continue;
                }
                let local_start = selected_range.start.saturating_sub(range.start).min(range.len());
                let local_end = selected_range.end.saturating_sub(range.start).min(range.len());
                let x0 = shaped.x_for_index(local_start) - scroll_x;
                let x1 = if selected_range.end > range.end {
                    shaped.x_for_index(range.len()) + px(4.0) - scroll_x
                } else {
                    shaped.x_for_index(local_end) - scroll_x
                };
                if x1 > x0 {
                    let y = bounds.origin.y + line_height * (idx as f32) - scroll_y;
                    selections.push(fill(
                        Bounds::new(point(bounds.origin.x + x0, y), size(x1 - x0, line_height)),
                        selection_color,
                    ));
                }
            }
        }

        let cursor = if focused && selected_range.is_empty() && cursor_visible {
            shaped_lines.get(caret_line).map(|shaped| {
                let x = if content.is_empty() {
                    px(0.0)
                } else {
                    shaped.x_for_index(caret_col)
                } - scroll_x;
                let y = bounds.origin.y + line_height * (caret_line as f32) - scroll_y + px(2.0);
                fill(
                    Bounds::new(point(bounds.origin.x + x, y), size(px(1.5), line_height - px(4.0))),
                    theme.foreground,
                )
            })
        } else {
            None
        };

        PrepaintState {
            lines: shaped_lines,
            line_ranges,
            cursor,
            selections,
            line_height,
            scroll_x,
            scroll_y,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let scroll_x = prepaint.scroll_x;
        let scroll_y = prepaint.scroll_y;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in prepaint.selections.drain(..) {
                window.paint_quad(quad);
            }

            for (idx, line) in prepaint.lines.iter().enumerate() {
                let origin = point(
                    bounds.origin.x - scroll_x,
                    bounds.origin.y + prepaint.line_height * (idx as f32) - scroll_y,
                );
                let _ = line.paint(origin, prepaint.line_height, TextAlign::Left, None, window, cx);
            }

            if let Some(cursor) = prepaint.cursor.take() {
                window.paint_quad(cursor);
            }
        });

        self.input.update(cx, |input, _cx| {
            input.last_lines = std::mem::take(&mut prepaint.lines);
            input.last_line_ranges = std::mem::take(&mut prepaint.line_ranges);
            input.last_bounds = Some(bounds);
            input.line_height = prepaint.line_height;
            input.scroll_x = scroll_x;
            input.scroll_y = scroll_y;
        });
    }
}
