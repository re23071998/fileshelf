//! Compact macOS Finder-inspired stacked file operation progress window.
//! Concurrent operations stack vertically in a single shared window that resizes automatically
//! and closes once all operations finish.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use fe_core::format_bytes;
use fe_win::{BgraImage, ByteProgress, ImageKind, Tracker};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, TitleBar, h_flex, progress::Progress, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const WINDOW_WIDTH: f32 = 472.0;
const TITLEBAR_HEIGHT: f32 = 24.0;
const ROW_HEIGHT: f32 = 76.0;
const MAX_VISIBLE_ROWS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ProgressIconKind {
    Copy,
    Move,
    Recycle,
    PermanentDelete,
    Compress,
    Extract,
}

#[derive(Clone)]
struct ProgressSnapshot {
    id: u64,
    icon_kind: ProgressIconKind,
    icon_image: Option<Arc<RenderImage>>,
    title: String,
    subtitle: String,
    current_item: String,
    work_total: u32,
    work_done: u32,
    finished: bool,
    started_at: Instant,
}

fn bgra_to_render_image(bgra: BgraImage) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(bgra.width, bgra.height, bgra.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

#[derive(Clone)]
pub struct OpProgressHandle {
    state: Arc<Mutex<ProgressSnapshot>>,
    pub bytes: Arc<ByteProgress>,
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
}

impl OpProgressHandle {
    /// Build a `fe_win::Tracker` wired to this stacked operation row.
    pub fn into_tracker(&self) -> Arc<Tracker> {
        let state = self.state.clone();
        let mut tracker = Tracker::new(
            Box::new(move |total, done, current| {
                if let Ok(mut s) = state.lock() {
                    if total > 0 {
                        s.work_total = total;
                        s.work_done = done.min(total);
                    }
                    if let Some(name) = current {
                        s.current_item = name;
                    }
                }
            }),
            self.cancel.clone(),
        );
        tracker.bytes = self.bytes.clone();
        tracker.paused = self.paused.clone();
        let state_retitle = self.state.clone();
        tracker.retitle = Some(Box::new(move |new_title| {
            if let Ok(mut s) = state_retitle.lock() {
                s.title = new_title;
            }
        }));
        Arc::new(tracker)
    }

    /// Update byte progress and current item name (used by archive extract/compress ops).
    pub fn set_progress(&self, done: u64, total: u64, current: String) {
        if total > 0 {
            self.bytes.set(done, total);
        }
        if !current.is_empty()
            && let Ok(mut s) = self.state.lock()
        {
            s.current_item = current;
        }
    }

    /// Block the worker thread while the user has paused this operation (returns `true` if cancelled).
    pub fn wait_if_paused(&self) -> bool {
        while self.paused.load(Ordering::Relaxed) {
            if self.cancel.load(Ordering::Relaxed) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        self.cancel.load(Ordering::Relaxed)
    }

    /// Mark this operation finished so its row is removed from the progress window.
    pub fn finish(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.finished = true;
        }
    }
}

struct ProgressCenter {
    ops: Mutex<Vec<OpProgressHandle>>,
    window_open: AtomicBool,
    next_id: AtomicU64,
}

fn center() -> &'static Arc<ProgressCenter> {
    static CENTER: OnceLock<Arc<ProgressCenter>> = OnceLock::new();
    CENTER.get_or_init(|| {
        Arc::new(ProgressCenter {
            ops: Mutex::new(Vec::new()),
            window_open: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
        })
    })
}

fn window_height_for(count: usize) -> f32 {
    let rows = count.clamp(1, MAX_VISIBLE_ROWS) as f32;
    TITLEBAR_HEIGHT + rows * ROW_HEIGHT
}

fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "Less than a minute".to_string();
    }
    let s = seconds.round() as u64;
    if s < 5 {
        "A few seconds".to_string()
    } else if s < 50 {
        format!("About {s} seconds")
    } else if s < 90 {
        "About a minute".to_string()
    } else if s < 3600 {
        let mins = (s + 30) / 60;
        format!("About {mins} minutes")
    } else {
        let hours = (s + 1800) / 3600;
        if hours == 1 {
            "About an hour".to_string()
        } else {
            format!("About {hours} hours")
        }
    }
}

struct ProgressWindowView {
    last_row_count: usize,
    _poll_task: Task<()>,
}

impl ProgressWindowView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _poll_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;

                let active_count = {
                    let mut ops = center().ops.lock().unwrap();
                    ops.retain(|op| !op.state.lock().map(|s| s.finished).unwrap_or(true));
                    ops.len()
                };

                let alive = this
                    .update_in(cx, |view, window, cx| {
                        if active_count == 0 {
                            center().window_open.store(false, Ordering::SeqCst);
                            window.remove_window();
                        } else {
                            if active_count != view.last_row_count {
                                view.last_row_count = active_count;
                                window.resize(size(
                                    px(WINDOW_WIDTH),
                                    px(window_height_for(active_count)),
                                ));
                            }
                            cx.notify();
                        }
                    })
                    .is_ok();

                if active_count == 0 || !alive {
                    center().window_open.store(false, Ordering::SeqCst);
                    break;
                }
            }
        });

        Self {
            last_row_count: 1,
            _poll_task,
        }
    }

    fn render_row(
        &self,
        op: &OpProgressHandle,
        index: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let snap = op.state.lock().unwrap().clone();
        let (bytes_done, bytes_total) = op.bytes.get();
        let paused = op.paused.load(Ordering::Relaxed);
        let cancelled = op.cancel.load(Ordering::Relaxed);

        let pct: f32 = if bytes_total > 0 {
            ((bytes_done as f64 / bytes_total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else if snap.work_total > 0 {
            ((snap.work_done as f64 / snap.work_total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        };

        let indeterminate = bytes_total == 0 && snap.work_total == 0;
        let elapsed_secs = snap.started_at.elapsed().as_secs_f64().max(0.001);

        let detail_line = if cancelled {
            "Stopping…".to_string()
        } else if bytes_total > 0 {
            if paused {
                format!(
                    "{} of {} – Paused",
                    format_bytes(bytes_done),
                    format_bytes(bytes_total)
                )
            } else {
                let bps = (bytes_done as f64 / elapsed_secs).max(0.0);
                let speed_str = if bps >= 1.0 {
                    format!("{}/s", format_bytes(bps as u64))
                } else {
                    "0 B/s".to_string()
                };
                let remaining_bytes = bytes_total.saturating_sub(bytes_done) as f64;
                let eta_str = if bps >= 1.0 {
                    format_eta(remaining_bytes / bps)
                } else {
                    "Calculating…".to_string()
                };
                format!(
                    "{} of {} – {} – {}",
                    format_bytes(bytes_done),
                    format_bytes(bytes_total),
                    speed_str,
                    eta_str
                )
            }
        } else if paused {
            "Paused".to_string()
        } else if indeterminate {
            if snap.current_item.is_empty() {
                snap.subtitle.clone()
            } else {
                snap.current_item.clone()
            }
        } else if snap.current_item.is_empty() {
            format!("{:.0}% complete", pct)
        } else {
            format!("{:.0}% – {}", pct, snap.current_item)
        };

        let (action_icon, icon_color) = match snap.icon_kind {
            ProgressIconKind::Copy => (AssetIcon::Copy, cx.theme().primary),
            ProgressIconKind::Move => (AssetIcon::FolderInput, cx.theme().primary),
            ProgressIconKind::Recycle => (AssetIcon::Recycle, cx.theme().warning),
            ProgressIconKind::PermanentDelete => (AssetIcon::Trash, cx.theme().danger),
            ProgressIconKind::Compress => (AssetIcon::FolderArchive, cx.theme().primary),
            ProgressIconKind::Extract => (AssetIcon::PackageOpen, cx.theme().primary),
        };

        let paused_flag = op.paused.clone();
        let cancel_flag = op.cancel.clone();
        let op_id = snap.id;

        h_flex()
            .id(("progress-row", op_id))
            .w_full()
            .h(px(ROW_HEIGHT))
            .px(px(14.0))
            .gap(px(12.0))
            .items_center()
            .when(index > 0, |row| {
                row.border_t_1().border_color(cx.theme().border)
            })
            .child(
                div()
                    .w(px(34.0))
                    .h(px(34.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .map(|slot| {
                        if let Some(icon_img) = snap.icon_image.clone() {
                            slot.child(
                                img(icon_img)
                                    .w(px(32.0))
                                    .h(px(32.0))
                                    .object_fit(ObjectFit::Contain),
                            )
                        } else {
                            slot.rounded(px(8.0))
                                .bg(cx.theme().secondary)
                                .child(Icon::new(action_icon).size(px(19.0)).text_color(icon_color))
                        }
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(snap.title),
                    )
                    .child(
                        Progress::new(("progress-bar", op_id))
                            .value(pct)
                            .loading(indeterminate && !paused),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(detail_line),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id(("progress-pause", op_id))
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded_full()
                            .bg(cx.theme().secondary)
                            .hover(|s| s.bg(cx.theme().accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .map(|btn| {
                                if paused {
                                    btn.pl(px(1.0)).child(
                                        Icon::new(IconName::Play)
                                            .size(px(11.0))
                                            .text_color(cx.theme().foreground),
                                    )
                                } else {
                                    // Two crisp solid bars instead of Lucide's hollow-stroke pause SVG,
                                    // which blurs at small sizes.
                                    btn.child(
                                        h_flex()
                                            .items_center()
                                            .justify_center()
                                            .gap(px(2.5))
                                            .child(
                                                div()
                                                    .w(px(2.0))
                                                    .h(px(9.0))
                                                    .rounded(px(0.75))
                                                    .bg(cx.theme().foreground),
                                            )
                                            .child(
                                                div()
                                                    .w(px(2.0))
                                                    .h(px(9.0))
                                                    .rounded(px(0.75))
                                                    .bg(cx.theme().foreground),
                                            ),
                                    )
                                }
                            })
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                if !cancelled {
                                    let was = paused_flag.load(Ordering::Relaxed);
                                    paused_flag.store(!was, Ordering::Relaxed);
                                }
                            }),
                    )
                    .child(
                        div()
                            .id(("progress-cancel", op_id))
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded_full()
                            .bg(cx.theme().secondary)
                            .hover(|s| s.bg(cx.theme().danger))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .child(
                                Icon::new(IconName::Close)
                                    .size(px(11.0))
                                    .text_color(cx.theme().foreground),
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                cancel_flag.store(true, Ordering::Relaxed);
                            }),
                    ),
            )
    }
}

impl Render for ProgressWindowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ops: Vec<OpProgressHandle> = {
            let guard = center().ops.lock().unwrap();
            guard
                .iter()
                .filter(|op| !op.state.lock().map(|s| s.finished).unwrap_or(true))
                .cloned()
                .collect()
        };

        let rows: Vec<AnyElement> = ops
            .iter()
            .enumerate()
            .map(|(idx, op)| self.render_row(op, idx, cx).into_any_element())
            .collect();

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                // Compact frameless titlebar with no title text and small minimize + close on the right.
                h_flex()
                    .w_full()
                    .h(px(TITLEBAR_HEIGHT))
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
                                    .id("progress-win-min")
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
                                    .id("progress-win-close")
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
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        if let Ok(guard) = center().ops.lock() {
                                            for op in guard.iter() {
                                                op.cancel.store(true, Ordering::Relaxed);
                                            }
                                        }
                                        center().window_open.store(false, Ordering::SeqCst);
                                        window.remove_window();
                                    }),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .children(rows),
            )
    }
}

/// Add an operation to the shared Finder-style progress window (opening the window if not already
/// visible, or stacking it as a new row if one is already open).
/// Pass `icon_path = Some(path)` for single-item operations to show that item's shell icon,
/// or `None` for multi-item operations to show the generic icon.
pub fn open_progress_window(
    icon_kind: ProgressIconKind,
    icon_path: Option<PathBuf>,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    cx: &mut App,
) -> OpProgressHandle {
    let id = center().next_id.fetch_add(1, Ordering::Relaxed);
    let state = Arc::new(Mutex::new(ProgressSnapshot {
        id,
        icon_kind,
        icon_image: None,
        title: title.into(),
        subtitle: subtitle.into(),
        current_item: String::new(),
        work_total: 0,
        work_done: 0,
        finished: false,
        started_at: Instant::now(),
    }));

    if let Some(path) = icon_path {
        let state_for_icon = state.clone();
        std::thread::Builder::new()
            .name("fe-progress-icon".into())
            .spawn(move || {
                if let Some(bgra) = fe_win::icons::fetch_shell_image(&path, 48, ImageKind::Icon)
                    && let Some(render_img) = bgra_to_render_image(bgra)
                    && let Ok(mut s) = state_for_icon.lock()
                {
                    s.icon_image = Some(render_img);
                }
            })
            .ok();
    }

    let handle = OpProgressHandle {
        state,
        bytes: Arc::new(ByteProgress::default()),
        cancel: Arc::new(AtomicBool::new(false)),
        paused: Arc::new(AtomicBool::new(false)),
    };

    let row_count = {
        let mut ops = center().ops.lock().unwrap();
        ops.retain(|op| !op.state.lock().map(|s| s.finished).unwrap_or(true));
        ops.push(handle.clone());
        ops.len()
    };

    if center()
        .window_open
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let bounds = Bounds::centered(
            None,
            size(px(WINDOW_WIDTH), px(window_height_for(row_count))),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_WIDTH), px(window_height_for(1)))),
            is_resizable: false,
            ..TitleBar::window_options()
        };

        gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("");
            cx.new(|cx| ProgressWindowView::new(window, cx))
        })
        .detach_and_log_err(cx);
    }

    handle
}
