//! `Customize View…` dialog for adjusting view-mode presentation settings
//! (`as Large Icons`, `as Icons`, and `as Small Icons`).

use fe_core::{
    FolderViewSettings, ICONS_SIZE_DEFAULT, ICONS_SIZE_MAX, ICONS_SIZE_MIN, ICONS_SIZE_STEP,
    ICONS_SPACING_DEFAULT, ICONS_SPACING_MAX, ICONS_SPACING_MIN, ICONS_SPACING_STEP,
    LARGE_ICONS_SIZE_DEFAULT, LARGE_ICONS_SIZE_MAX, LARGE_ICONS_SIZE_MIN, LARGE_ICONS_SIZE_STEP,
    LARGE_ICONS_SPACING_DEFAULT, LARGE_ICONS_SPACING_MAX, LARGE_ICONS_SPACING_MIN,
    LARGE_ICONS_SPACING_STEP, SMALL_ICONS_SPACING_DEFAULT, SMALL_ICONS_SPACING_MAX,
    SMALL_ICONS_SPACING_MIN, SMALL_ICONS_SPACING_STEP, VirtualLocation,
};
use gpui_kit::component::{
    ActiveTheme, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use gpui_kit::*;

use crate::shell::ExplorerShell;

struct CustomizeViewBody {
    shell: Entity<ExplorerShell>,
    scope_label: String,
    large_size: u32,
    large_spacing: u32,
    icons_size: u32,
    icons_spacing: u32,
    small_spacing: u32,
    large_size_slider: Entity<SliderState>,
    large_spacing_slider: Entity<SliderState>,
    icons_size_slider: Entity<SliderState>,
    icons_spacing_slider: Entity<SliderState>,
    small_spacing_slider: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl CustomizeViewBody {
    fn new(
        shell: Entity<ExplorerShell>,
        initial: FolderViewSettings,
        scope_label: String,
        cx: &mut Context<Self>,
    ) -> Self {

        let large_size_slider = cx.new(|_| {
            SliderState::new()
                .min(LARGE_ICONS_SIZE_MIN as f32)
                .max(LARGE_ICONS_SIZE_MAX as f32)
                .step(LARGE_ICONS_SIZE_STEP as f32)
                .default_value(initial.large_icons_size as f32)
        });
        let large_spacing_slider = cx.new(|_| {
            SliderState::new()
                .min(LARGE_ICONS_SPACING_MIN as f32)
                .max(LARGE_ICONS_SPACING_MAX as f32)
                .step(LARGE_ICONS_SPACING_STEP as f32)
                .default_value(initial.large_icons_spacing as f32)
        });
        let icons_size_slider = cx.new(|_| {
            SliderState::new()
                .min(ICONS_SIZE_MIN as f32)
                .max(ICONS_SIZE_MAX as f32)
                .step(ICONS_SIZE_STEP as f32)
                .default_value(initial.icons_size as f32)
        });
        let icons_spacing_slider = cx.new(|_| {
            SliderState::new()
                .min(ICONS_SPACING_MIN as f32)
                .max(ICONS_SPACING_MAX as f32)
                .step(ICONS_SPACING_STEP as f32)
                .default_value(initial.icons_spacing as f32)
        });
        let small_spacing_slider = cx.new(|_| {
            SliderState::new()
                .min(SMALL_ICONS_SPACING_MIN as f32)
                .max(SMALL_ICONS_SPACING_MAX as f32)
                .step(SMALL_ICONS_SPACING_STEP as f32)
                .default_value(initial.small_icons_spacing as f32)
        });

        let mut subs = Vec::with_capacity(5);

        subs.push(cx.subscribe(&large_size_slider, |this, _, event: &SliderEvent, cx| {
            let (val, persist) = match event {
                SliderEvent::Change(v) => (v.start().round() as u32, false),
                SliderEvent::Release(v) => (v.start().round() as u32, true),
            };
            let clamped = val.clamp(LARGE_ICONS_SIZE_MIN, LARGE_ICONS_SIZE_MAX);
            this.large_size = clamped;
            this.shell.update(cx, |shell, cx| {
                shell.update_active_folder_view_live(
                    persist,
                    |s| s.large_icons_size = clamped,
                    cx,
                );
            });
            cx.notify();
        }));

        subs.push(cx.subscribe(&large_spacing_slider, |this, _, event: &SliderEvent, cx| {
            let (val, persist) = match event {
                SliderEvent::Change(v) => (v.start().round() as u32, false),
                SliderEvent::Release(v) => (v.start().round() as u32, true),
            };
            let clamped = val.clamp(LARGE_ICONS_SPACING_MIN, LARGE_ICONS_SPACING_MAX);
            this.large_spacing = clamped;
            this.shell.update(cx, |shell, cx| {
                shell.update_active_folder_view_live(
                    persist,
                    |s| s.large_icons_spacing = clamped,
                    cx,
                );
            });
            cx.notify();
        }));

        subs.push(cx.subscribe(&icons_size_slider, |this, _, event: &SliderEvent, cx| {
            let (val, persist) = match event {
                SliderEvent::Change(v) => (v.start().round() as u32, false),
                SliderEvent::Release(v) => (v.start().round() as u32, true),
            };
            let clamped = val.clamp(ICONS_SIZE_MIN, ICONS_SIZE_MAX);
            this.icons_size = clamped;
            this.shell.update(cx, |shell, cx| {
                shell.update_active_folder_view_live(persist, |s| s.icons_size = clamped, cx);
            });
            cx.notify();
        }));

        subs.push(cx.subscribe(&icons_spacing_slider, |this, _, event: &SliderEvent, cx| {
            let (val, persist) = match event {
                SliderEvent::Change(v) => (v.start().round() as u32, false),
                SliderEvent::Release(v) => (v.start().round() as u32, true),
            };
            let clamped = val.clamp(ICONS_SPACING_MIN, ICONS_SPACING_MAX);
            this.icons_spacing = clamped;
            this.shell.update(cx, |shell, cx| {
                shell.update_active_folder_view_live(persist, |s| s.icons_spacing = clamped, cx);
            });
            cx.notify();
        }));

        subs.push(cx.subscribe(&small_spacing_slider, |this, _, event: &SliderEvent, cx| {
            let (val, persist) = match event {
                SliderEvent::Change(v) => (v.start().round() as u32, false),
                SliderEvent::Release(v) => (v.start().round() as u32, true),
            };
            let clamped = val.clamp(SMALL_ICONS_SPACING_MIN, SMALL_ICONS_SPACING_MAX);
            this.small_spacing = clamped;
            this.shell.update(cx, |shell, cx| {
                shell.update_active_folder_view_live(
                    persist,
                    |s| s.small_icons_spacing = clamped,
                    cx,
                );
            });
            cx.notify();
        }));

        Self {
            shell,
            scope_label,
            large_size: initial.large_icons_size,
            large_spacing: initial.large_icons_spacing,
            icons_size: initial.icons_size,
            icons_spacing: initial.icons_spacing,
            small_spacing: initial.small_icons_spacing,
            large_size_slider,
            large_spacing_slider,
            icons_size_slider,
            icons_spacing_slider,
            small_spacing_slider,
            _subscriptions: subs,
        }
    }

    fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.large_size = LARGE_ICONS_SIZE_DEFAULT;
        self.large_spacing = LARGE_ICONS_SPACING_DEFAULT;
        self.icons_size = ICONS_SIZE_DEFAULT;
        self.icons_spacing = ICONS_SPACING_DEFAULT;
        self.small_spacing = SMALL_ICONS_SPACING_DEFAULT;

        self.large_size_slider.update(cx, |s, cx| {
            s.set_value(LARGE_ICONS_SIZE_DEFAULT as f32, window, cx);
        });
        self.large_spacing_slider.update(cx, |s, cx| {
            s.set_value(LARGE_ICONS_SPACING_DEFAULT as f32, window, cx);
        });
        self.icons_size_slider.update(cx, |s, cx| {
            s.set_value(ICONS_SIZE_DEFAULT as f32, window, cx);
        });
        self.icons_spacing_slider.update(cx, |s, cx| {
            s.set_value(ICONS_SPACING_DEFAULT as f32, window, cx);
        });
        self.small_spacing_slider.update(cx, |s, cx| {
            s.set_value(SMALL_ICONS_SPACING_DEFAULT as f32, window, cx);
        });

        self.shell.update(cx, |shell, cx| {
            shell.update_active_folder_view_live(
                true,
                |s| {
                    s.large_icons_size = LARGE_ICONS_SIZE_DEFAULT;
                    s.large_icons_spacing = LARGE_ICONS_SPACING_DEFAULT;
                    s.icons_size = ICONS_SIZE_DEFAULT;
                    s.icons_spacing = ICONS_SPACING_DEFAULT;
                    s.small_icons_spacing = SMALL_ICONS_SPACING_DEFAULT;
                },
                cx,
            );
        });
        cx.notify();
    }
}

fn render_slider_row(
    label: &'static str,
    value_text: String,
    slider: &Entity<SliderState>,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap(px(6.0))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(cx.theme().foreground)
                        .child(value_text),
                ),
        )
        .child(Slider::new(slider))
}

impl Render for CustomizeViewBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap(px(14.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(self.scope_label.clone()),
            )
            // Section 1: as Large Icons
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(format!(
                                "as Large Icons: {}×{}",
                                self.large_size, self.large_size
                            )),
                    )
                    .child(render_slider_row(
                        "Icon size",
                        format!("{} px", self.large_size),
                        &self.large_size_slider,
                        cx,
                    ))
                    .child(render_slider_row(
                        "Grid spacing",
                        format!("{} px", self.large_spacing),
                        &self.large_spacing_slider,
                        cx,
                    )),
            )
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            // Section 2: as Icons
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(format!(
                                "as Icons: {}×{}",
                                self.icons_size, self.icons_size
                            )),
                    )
                    .child(render_slider_row(
                        "Icon size",
                        format!("{} px", self.icons_size),
                        &self.icons_size_slider,
                        cx,
                    ))
                    .child(render_slider_row(
                        "Grid spacing",
                        format!("{} px", self.icons_spacing),
                        &self.icons_spacing_slider,
                        cx,
                    )),
            )
            .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
            // Section 3: as Small Icons
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child("as Small Icons"),
                    )
                    .child(render_slider_row(
                        "Horizontal spacing",
                        format!("{} px", self.small_spacing),
                        &self.small_spacing_slider,
                        cx,
                    )),
            )
    }
}

impl ExplorerShell {
    pub(crate) fn open_customize_view_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_tab = self.workspace.active_pane().active_tab();
        let path = active_tab.path().to_path_buf();
        if VirtualLocation::from_path(&path) == Some(VirtualLocation::Home) {
            return;
        }

        let initial = active_tab.view_settings();
        let using_global = crate::settings::is_using_global_view(&path, cx);
        let scope_label = if using_global {
            "Editing Global View Settings (inherited by folders using global defaults)".to_string()
        } else {
            let folder_name = active_tab.title();
            format!("Editing Per-Folder Settings for “{folder_name}”")
        };

        let shell = cx.entity().clone();
        let body = cx.new(|cx| CustomizeViewBody::new(shell, initial, scope_label, cx));

        window.open_dialog(cx, move |dialog, _, _| {
            let body_for_reset = body.clone();
            let body_for_render = body.clone();

            dialog
                .title("Customize View")
                .w(px(400.0))
                .child(body_for_render)
                .footer(
                    DialogFooter::new()
                        .justify_between()
                        .child(
                            Button::new("customize-view-reset")
                                .outline()
                                .label("Reset Defaults")
                                .on_click(move |_, window, cx| {
                                    body_for_reset.update(cx, |body, cx| {
                                        body.reset_defaults(window, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("customize-view-done")
                                .primary()
                                .label("Done")
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                    window.refresh();
                                }),
                        ),
                )
        });
    }
}
