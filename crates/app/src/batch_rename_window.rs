//! Multi-file Batch Rename as its own movable, resizable window.
//!
//! The window is bound to the items it was opened for: it snapshots their names and the sibling
//! names of the folder, previews the result live, and hands the final `(old, new)` pairs back to
//! the shell (in the main window) to execute, so undo, dry-run, and error reporting stay in one
//! place.

use std::cell::RefCell;
use std::path::PathBuf;

use fe_core::{CaseKind, PaneId, RenameError, RenameItem, RenameMode, RenameSpec, compute_batch_rename};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::{Disableable as _, StyledExt as _};
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    radio::{Radio, RadioGroup},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dialogs::{DIALOG_BTN_H, DIALOG_PRIMARY_BTN_H};
use crate::shell::ExplorerShell;

const WINDOW_W: f32 = 680.0;
const WINDOW_H: f32 = 600.0;
const MIN_W: f32 = 620.0;
const MIN_H: f32 = 460.0;

const TITLEBAR_HEIGHT: f32 = 24.0;

/// Every mode lays its options out in the same two fixed-height rows, so switching modes never
/// moves the preview below it.
const FIELDS_ROW_H: f32 = 52.0;
const EXTRAS_ROW_H: f32 = 28.0;

/// Table metrics matching the main file list's Details view mode.
const TABLE_HEADER_H: f32 = 24.0;
const ROW_HEIGHT: f32 = 22.0;
const ROW_FONT_SIZE: f32 = 13.0;
const ROW_ICON_SIZE: f32 = 16.0;
const ROW_INSET_X: f32 = 2.0;
const ROW_INNER_PX: f32 = 4.0;
const CELL_PX: f32 = 8.0;

thread_local! {
    /// The single open batch-rename window, so a second `F2` replaces it instead of stacking.
    static OPEN_WINDOW: RefCell<Option<AnyWindowHandle>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    FindReplace,
    Template,
    AddText,
    Case,
}

impl Mode {
    const ALL: [Mode; 4] = [Mode::FindReplace, Mode::Template, Mode::AddText, Mode::Case];

    fn label(self) -> &'static str {
        match self {
            Mode::FindReplace => "Find & replace",
            Mode::Template => "Template",
            Mode::AddText => "Add text",
            Mode::Case => "Change case",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStatus {
    Unchanged,
    Changed,
    Error,
}

struct PreviewRow {
    old: SharedString,
    /// New name, or the error message when `status == Error`.
    new: SharedString,
    is_dir: bool,
    status: RowStatus,
}

/// Inputs to open the window with, gathered by the shell from the active pane.
pub(crate) struct BatchRenameRequest {
    pub shell: WeakEntity<ExplorerShell>,
    pub main_window: AnyWindowHandle,
    pub main_bounds: Bounds<Pixels>,
    pub display_bounds: Option<Bounds<Pixels>>,
    pub pane_id: PaneId,
    pub parent_dir: PathBuf,
    pub items: Vec<RenameItem>,
    pub existing: Vec<String>,
}

/// Open (or replace) the batch-rename window centered over the main window.
pub(crate) fn open_batch_rename_window(req: BatchRenameRequest, cx: &mut App) {
    if let Some(old) = OPEN_WINDOW.with(|w| w.borrow_mut().take()) {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }

    let win_size = size(px(WINDOW_W), px(WINDOW_H));
    let center = req.main_bounds.center();
    let mut x = center.x - win_size.width / 2.0;
    let mut y = center.y - win_size.height / 2.0;
    if let Some(screen) = req.display_bounds {
        let max_x = (screen.right() - win_size.width).max(screen.left());
        let max_y = (screen.bottom() - win_size.height).max(screen.top());
        x = x.clamp(screen.left(), max_x);
        y = y.clamp(screen.top(), max_y);
    }
    let bounds = Bounds::new(point(x, y), win_size);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_W), px(MIN_H))),
        is_resizable: true,
        ..TitleBar::window_options()
    };
    let title = format!("Rename {} items", req.items.len());

    gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(&title);
        let handle = window.window_handle();
        OPEN_WINDOW.with(|w| *w.borrow_mut() = Some(handle));
        cx.new(|cx| BatchRenameWindow::new(req, window, cx))
    })
    .detach_and_log_err(cx);
}

pub(crate) struct BatchRenameWindow {
    shell: WeakEntity<ExplorerShell>,
    main_window: AnyWindowHandle,
    pane_id: PaneId,
    parent_dir: PathBuf,
    items: Vec<RenameItem>,
    existing: Vec<String>,

    mode: Mode,
    include_ext: bool,
    match_case: bool,
    use_regex: bool,
    case_kind: CaseKind,

    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    template_input: Entity<InputState>,
    start_input: Entity<InputState>,
    step_input: Entity<InputState>,
    prefix_input: Entity<InputState>,
    suffix_input: Entity<InputState>,

    focus_handle: FocusHandle,
    list_handle: UniformListScrollHandle,

    preview: Vec<PreviewRow>,
    changed: usize,
    errors: usize,
    /// A mode-level problem that blocks renaming (bad counter input, invalid regex).
    blocker: Option<String>,

    _subs: Vec<Subscription>,
}

impl BatchRenameWindow {
    fn new(req: BatchRenameRequest, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, value: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let find_input = input("Text to find", "", window, cx);
        let replace_input = input("Leave empty to remove", "", window, cx);
        let template_input = input("e.g. Photo {n:03}", "{name} {n:03}", window, cx);
        let start_input = input("1", "1", window, cx);
        let step_input = input("1", "1", window, cx);
        let prefix_input = input("Text before the name", "", window, cx);
        let suffix_input = input("Text after the name", "", window, cx);

        let mut subs = Vec::new();
        for inp in [
            &find_input,
            &replace_input,
            &template_input,
            &start_input,
            &step_input,
            &prefix_input,
            &suffix_input,
        ] {
            subs.push(cx.subscribe_in(inp, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.refresh(cx),
                InputEvent::PressEnter { .. } => this.apply(window, cx),
                _ => {}
            }));
        }

        let mut this = Self {
            shell: req.shell,
            main_window: req.main_window,
            pane_id: req.pane_id,
            parent_dir: req.parent_dir,
            items: req.items,
            existing: req.existing,
            mode: Mode::FindReplace,
            include_ext: false,
            match_case: false,
            use_regex: false,
            case_kind: CaseKind::Title,
            find_input,
            replace_input,
            template_input,
            start_input,
            step_input,
            prefix_input,
            suffix_input,
            focus_handle: cx.focus_handle(),
            list_handle: UniformListScrollHandle::new(),
            preview: Vec::new(),
            changed: 0,
            errors: 0,
            blocker: None,
            _subs: subs,
        };
        this.refresh(cx);
        this.focus_mode_input(window, cx);
        this
    }

    // ---------------------------------------------------------------------
    // State
    // ---------------------------------------------------------------------

    fn spec(&self, cx: &App) -> Result<RenameSpec, String> {
        let text = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let mode = match self.mode {
            Mode::FindReplace => RenameMode::FindReplace {
                find: text(&self.find_input),
                replace: text(&self.replace_input),
                case_insensitive: !self.match_case,
                regex: self.use_regex,
            },
            Mode::Template => {
                let parse = |e: &Entity<InputState>, what: &str| -> Result<i64, String> {
                    let raw = text(e);
                    let raw = raw.trim();
                    if raw.is_empty() {
                        return Ok(1);
                    }
                    raw.parse::<i64>()
                        .map_err(|_| format!("{what} must be a whole number"))
                };
                RenameMode::Pattern {
                    pattern: text(&self.template_input),
                    start: parse(&self.start_input, "Start at")?,
                    step: parse(&self.step_input, "Step")?,
                }
            }
            Mode::AddText => RenameMode::PrefixSuffix {
                prefix: text(&self.prefix_input),
                suffix: text(&self.suffix_input),
            },
            Mode::Case => RenameMode::Case(self.case_kind),
        };
        Ok(RenameSpec {
            mode,
            include_ext: self.include_ext,
            existing: self.existing.clone(),
        })
    }

    /// Recompute the preview once per state change (not per frame).
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.blocker = None;
        let results = match self.spec(cx) {
            Ok(spec) => compute_batch_rename(&self.items, &spec),
            Err(msg) => {
                self.blocker = Some(msg);
                self.items.iter().map(|i| Ok(i.name.clone())).collect()
            }
        };

        // An invalid regex fails every row identically; surface it once in the footer instead.
        if let Some(Err(RenameError::BadRegex(msg))) = results.first() {
            self.blocker = Some(format!("Invalid regular expression: {msg}"));
        }
        let bad_regex = self.blocker.is_some();

        self.preview = self
            .items
            .iter()
            .zip(results)
            .map(|(item, res)| {
                let (new, status) = match res {
                    Ok(n) if n == item.name => (n, RowStatus::Unchanged),
                    Ok(n) => (n, RowStatus::Changed),
                    Err(_) if bad_regex => (item.name.clone(), RowStatus::Unchanged),
                    Err(e) => (e.to_string(), RowStatus::Error),
                };
                PreviewRow {
                    old: item.name.clone().into(),
                    new: new.into(),
                    is_dir: item.is_dir,
                    status,
                }
            })
            .collect();
        self.changed = self
            .preview
            .iter()
            .filter(|r| r.status == RowStatus::Changed)
            .count();
        self.errors = self
            .preview
            .iter()
            .filter(|r| r.status == RowStatus::Error)
            .count();
        cx.notify();
    }

    fn can_apply(&self) -> bool {
        self.blocker.is_none() && self.errors == 0 && self.changed > 0
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.refresh(cx);
        }
        self.focus_mode_input(window, cx);
    }

    fn cycle_mode(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = Mode::ALL.len() as isize;
        let next = (self.mode.index() as isize + delta).rem_euclid(n) as usize;
        self.set_mode(Mode::ALL[next], window, cx);
    }

    fn focus_mode_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match self.mode {
            Mode::FindReplace => Some(&self.find_input),
            Mode::Template => Some(&self.template_input),
            Mode::AddText => Some(&self.prefix_input),
            Mode::Case => None,
        };
        match target {
            Some(input) => input.update(cx, |s, cx| s.focus(window, cx)),
            None => window.focus(&self.focus_handle, cx),
        }
    }

    fn insert_token(&mut self, token: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.template_input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(token, window, cx);
        });
        self.refresh(cx);
    }

    fn close(&mut self, window: &mut Window) {
        OPEN_WINDOW.with(|w| w.borrow_mut().take());
        window.remove_window();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self.main_window;
        self.close(window);
        let _ = main.update(cx, |_, window, _| window.activate_window());
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_apply() {
            return;
        }
        let pairs: Vec<(String, String)> = self
            .preview
            .iter()
            .filter(|r| r.status == RowStatus::Changed)
            .map(|r| (r.old.to_string(), r.new.to_string()))
            .collect();
        let shell = self.shell.clone();
        let pane_id = self.pane_id;
        let parent = self.parent_dir.clone();

        self.close(window);
        let _ = self.main_window.update(cx, move |_, window, cx| {
            window.activate_window();
            let _ = shell.update(cx, |shell, cx| {
                shell.execute_batch_rename(pane_id, parent, pairs, window, cx);
            });
        });
    }

    // ---------------------------------------------------------------------
    // Rendering
    // ---------------------------------------------------------------------

    fn field(label: &'static str, input: &Entity<InputState>, cleanable: bool, cx: &App) -> Div {
        v_flex()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(Input::new(input).small().cleanable(cleanable))
    }

    fn render_fields_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let row = h_flex().h(px(FIELDS_ROW_H)).items_end().gap_3().w_full();
        match self.mode {
            Mode::FindReplace => row
                .child(Self::field("Find", &self.find_input, true, cx).flex_1())
                .child(Self::field("Replace with", &self.replace_input, true, cx).flex_1()),
            Mode::Template => row
                .child(Self::field("Name template", &self.template_input, true, cx).flex_1())
                .child(Self::field("Start at", &self.start_input, false, cx).w(px(84.0)))
                .child(Self::field("Step", &self.step_input, false, cx).w(px(84.0))),
            Mode::AddText => row
                .child(Self::field("Add before", &self.prefix_input, true, cx).flex_1())
                .child(Self::field("Add after", &self.suffix_input, true, cx).flex_1()),
            Mode::Case => {
                let selected = match self.case_kind {
                    CaseKind::Lower => 0,
                    CaseKind::Upper => 1,
                    CaseKind::Title => 2,
                };
                row.child(
                    v_flex()
                        .gap(px(8.0))
                        .pb(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Change names to"),
                        )
                        .child(
                            RadioGroup::horizontal("br-case")
                                .selected_index(Some(selected))
                                .child(Radio::new("br-case-lower").label("lowercase"))
                                .child(Radio::new("br-case-upper").label("UPPERCASE"))
                                .child(Radio::new("br-case-title").label("Title Case"))
                                .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                    this.case_kind = match ix {
                                        0 => CaseKind::Lower,
                                        1 => CaseKind::Upper,
                                        _ => CaseKind::Title,
                                    };
                                    this.refresh(cx);
                                })),
                        ),
                )
            }
        }
        .into_any_element()
    }

    fn render_extras_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let content: AnyElement = match self.mode {
            Mode::FindReplace => h_flex()
                .gap_4()
                .child(
                    Checkbox::new("br-match-case")
                        .label("Match case")
                        .checked(self.match_case)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            this.match_case = *v;
                            this.refresh(cx);
                        })),
                )
                .child(
                    Checkbox::new("br-regex")
                        .label("Regular expression")
                        .checked(self.use_regex)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            this.use_regex = *v;
                            this.refresh(cx);
                        })),
                )
                .into_any_element(),
            Mode::Template => {
                const TOKENS: [(&str, &str); 7] = [
                    ("{name}", "Original name"),
                    ("{n}", "Counter: 1, 2, 3"),
                    ("{n:03}", "Zero-padded counter: 001, 002"),
                    ("{ext}", "Extension without the dot"),
                    ("{date}", "Date modified (YYYY-MM-DD)"),
                    ("{created}", "Date created (YYYY-MM-DD)"),
                    ("{today}", "Today's date (YYYY-MM-DD)"),
                ];
                h_flex()
                    .gap(px(4.0))
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .mr(px(2.0))
                            .child("Insert"),
                    )
                    .children(TOKENS.iter().enumerate().map(|(i, (token, help))| {
                        let token: &'static str = token;
                        Button::new(("br-token", i))
                            .outline()
                            .xsmall()
                            .compact()
                            .label(token)
                            .tooltip(*help)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_token(token, window, cx);
                            }))
                    }))
                    .into_any_element()
            }
            Mode::AddText => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(if self.include_ext {
                    "Text is added before the name and after the extension."
                } else {
                    "Text is added around the name, before the extension."
                })
                .into_any_element(),
            Mode::Case => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(if self.include_ext {
                    "Changes apply to both the name and its extension."
                } else {
                    "File extensions stay unchanged."
                })
                .into_any_element(),
        };

        h_flex()
            .h(px(EXTRAS_ROW_H))
            .w_full()
            .items_center()
            .child(content)
            .into_any_element()
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.preview.len();
        let header_cell = |text: &'static str, show_right_border: bool| {
            h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(CELL_PX))
                .items_center()
                .overflow_hidden()
                .when(show_right_border, |this| {
                    this.border_r_1().border_color(cx.theme().table_row_border)
                })
                .child(div().truncate().child(text))
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded(px(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().table)
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(TABLE_HEADER_H))
                    .flex_shrink_0()
                    .w_full()
                    .px(px(ROW_INSET_X + ROW_INNER_PX))
                    .items_center()
                    .bg(cx.theme().table_head)
                    .text_color(cx.theme().table_head_foreground)
                    .border_b_1()
                    .border_color(cx.theme().table_row_border)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(header_cell("Current name", true))
                    .child(header_cell("New name", false)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(cx.theme().table)
                    .child(
                        uniform_list(
                            "br-preview",
                            count,
                            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                                range
                                    .map(|ix| this.render_preview_row(ix, cx).into_any_element())
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.list_handle)
                        .size_full(),
                    )
                    .child(Scrollbar::vertical(&self.list_handle).id("br-preview-scrollbar")),
            )
    }

    fn render_preview_row(&self, ix: usize, cx: &Context<Self>) -> impl IntoElement {
        let row = &self.preview[ix];
        let theme = cx.theme();
        let is_error = row.status == RowStatus::Error;
        let (old_color, new_color) = match row.status {
            RowStatus::Unchanged => (theme.muted_foreground, theme.muted_foreground),
            RowStatus::Changed => (theme.foreground, theme.primary),
            RowStatus::Error => (theme.foreground, theme.danger),
        };
        let kind_icon = if row.is_dir {
            AssetIcon::Folder
        } else {
            AssetIcon::File
        };

        let arrow_color = match row.status {
            RowStatus::Unchanged => theme.muted_foreground.opacity(0.45),
            RowStatus::Changed => theme.primary,
            RowStatus::Error => theme.danger,
        };

        div().w_full().px(px(ROW_INSET_X)).child(
            h_flex()
                .id(("br-row", ix))
                .h(px(ROW_HEIGHT))
                .w_full()
                .px(px(ROW_INNER_PX))
                .rounded(px(4.0))
                .items_center()
                .text_size(px(ROW_FONT_SIZE))
                .when(is_error, |r| r.bg(theme.danger.opacity(0.10)))
                .when(!is_error, |r| {
                    r.when(ix % 2 == 1, |row| {
                        row.bg(theme.secondary.opacity(0.28))
                    })
                    .hover(|style| style.bg(theme.table_hover))
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .px(px(CELL_PX))
                        .gap(px(6.0))
                        .items_center()
                        .child(
                            Icon::new(kind_icon)
                                .size(px(ROW_ICON_SIZE))
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(old_color)
                                .child(row.old.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .px(px(CELL_PX))
                        .gap(px(6.0))
                        .items_center()
                        .child(if is_error {
                            Icon::new(AssetIcon::TriangleAlert)
                                .size(px(13.0))
                                .flex_shrink_0()
                                .text_color(theme.danger)
                        } else {
                            Icon::new(AssetIcon::ArrowRight)
                                .size(px(13.0))
                                .flex_shrink_0()
                                .text_color(arrow_color)
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(new_color)
                                .when(row.status == RowStatus::Changed, |d| d.font_medium())
                                .child(row.new.clone()),
                        ),
                ),
        )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.preview.len();
        let (status_text, is_problem): (String, bool) = if let Some(msg) = &self.blocker {
            (msg.clone(), true)
        } else if self.errors > 0 {
            let noun = if self.errors == 1 { "name has" } else { "names have" };
            (format!("{} {noun} a problem. Fix it to continue.", self.errors), true)
        } else if self.changed == 0 {
            ("No names change yet".to_string(), false)
        } else {
            (format!("{} of {total} items will be renamed", self.changed), false)
        };
        let can_apply = self.can_apply();

        h_flex()
            .flex_shrink_0()
            .w_full()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(6.0))
                    .items_center()
                    .text_xs()
                    .text_color(if is_problem {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .when(is_problem, |d| {
                        d.child(
                            Icon::new(AssetIcon::TriangleAlert)
                                .size(px(13.0))
                                .flex_shrink_0(),
                        )
                    })
                    .child(div().min_w_0().truncate().child(status_text)),
            )
            .child(
                // WinUI 3 order, matching the app's other dialogs: primary first, Cancel last.
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        Button::new("br-apply")
                            .primary()
                            .h(px(DIALOG_PRIMARY_BTN_H))
                            .min_w(px(88.0))
                            .label("Rename")
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                    .child(
                        Button::new("br-cancel")
                            .outline()
                            .h(px(DIALOG_BTN_H))
                            .min_w(px(88.0))
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    ),
            )
    }
}

impl Render for BatchRenameWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("batch-rename-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let mods = ev.keystroke.modifiers;
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.cancel(window, cx);
                    }
                    "tab" if mods.control => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cycle_mode(if mods.shift { -1 } else { 1 }, window, cx);
                    }
                    _ => {}
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "enter" && this.mode == Mode::Case {
                    cx.stop_propagation();
                    this.apply(window, cx);
                }
            }))
            .child(
                // Compact frameless titlebar matching the file operation progress window.
                h_flex()
                    .w_full()
                    .h(px(TITLEBAR_HEIGHT))
                    .flex_shrink_0()
                    .px(px(6.0))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .window_control_area(WindowControlArea::Drag),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .id("br-win-min")
                                    .w(px(24.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(cx.theme().secondary))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .child(
                                        Icon::new(IconName::Minus)
                                            .size(px(11.0))
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.minimize_window();
                                    }),
                            )
                            .child(
                                div()
                                    .id("br-win-close")
                                    .w(px(24.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(cx.theme().danger))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .child(
                                        Icon::new(IconName::Close)
                                            .size(px(11.0))
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            this.cancel(window, cx);
                                        }),
                                    ),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pt_2()
                    .pb_4()
                    .gap_3()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                h_flex().gap(px(6.0)).children(Mode::ALL.iter().enumerate().map(
                                    |(ix, &mode)| {
                                        let active = mode == self.mode;
                                        div()
                                            .id(("br-mode", ix))
                                            .h(px(26.0))
                                            .px(px(12.0))
                                            .rounded_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_sm()
                                            .cursor_default()
                                            .when(active, |el| {
                                                el.bg(cx.theme().primary)
                                                    .text_color(cx.theme().primary_foreground)
                                                    .font_medium()
                                            })
                                            .when(!active, |el| {
                                                el.bg(cx.theme().secondary)
                                                    .text_color(cx.theme().foreground)
                                                    .hover(|s| {
                                                        s.bg(cx.theme().secondary_hover)
                                                            .text_color(
                                                                cx.theme().secondary_foreground,
                                                            )
                                                    })
                                            })
                                            .child(mode.label())
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, window, cx| {
                                                    this.set_mode(mode, window, cx);
                                                }),
                                            )
                                    },
                                )),
                            )
                            .child(
                                Checkbox::new("br-include-ext")
                                    .flex_shrink_0()
                                    .label("Include extension")
                                    .checked(self.include_ext)
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        this.include_ext = *v;
                                        this.refresh(cx);
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .gap_2()
                            .child(self.render_fields_row(cx))
                            .child(self.render_extras_row(cx)),
                    )
                    .child(self.render_preview(cx)),
            )
            .child(self.render_footer(cx))
    }
}
