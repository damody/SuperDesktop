use std::time::Duration;

use explorer_i18n::{Catalog, FluentArgs};
use gpui::{
    AnyElement, Context, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Task, Window, div, px, relative, rgb,
};
use platform_win::common::system_performance::{SystemPerformance, read_system_performance};

use crate::taskbar_settings::CommandSurfaceTokens;

pub struct SystemPerformanceView {
    catalog: Catalog,
    focus: FocusHandle,
    snapshot: Option<SystemPerformance>,
    cpu_percent: Option<u8>,
    _sampling: Task<()>,
}

impl SystemPerformanceView {
    pub fn new(catalog: Catalog, cx: &mut Context<Self>) -> Self {
        let sampling = cx.spawn(async move |view, cx| {
            let background = cx.background_executor().clone();
            loop {
                let sample = background.spawn(async { read_system_performance() }).await;
                if view
                    .update(cx, |view, cx| {
                        let cpu_percent = sample
                            .cpu
                            .zip(view.snapshot.and_then(|previous| previous.cpu))
                            .and_then(|(current, previous)| current.utilization_since(previous));
                        let changed = view.snapshot.is_none_or(|previous| {
                            previous.memory != sample.memory
                                || previous.process_count != sample.process_count
                                || previous.cpu.map(|cpu| cpu.group)
                                    != sample.cpu.map(|cpu| cpu.group)
                        }) || view.cpu_percent != cpu_percent;
                        view.snapshot = Some(sample);
                        view.cpu_percent = cpu_percent;
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                background.timer(Duration::from_secs(1)).await;
            }
        });
        Self {
            catalog,
            focus: cx.focus_handle(),
            snapshot: None,
            cpu_percent: None,
            _sampling: sampling,
        }
    }

    pub fn has_measurements(&self) -> bool {
        self.cpu_percent.is_some()
            && self
                .snapshot
                .is_some_and(|sample| sample.memory.is_some() && sample.process_count.is_some())
    }
}

impl Render for SystemPerformanceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.focus(&self.focus, cx);
        let catalog = self.catalog;
        let colors = CommandSurfaceTokens::current(window);
        let unknown = || catalog.t("desktop-performance-unavailable");
        let pending = || catalog.t("desktop-performance-sampling");
        let cpu = self.snapshot.and_then(|snapshot| snapshot.cpu);
        let cpu_label = if let Some(group) = cpu.and_then(|cpu| cpu.group) {
            let mut args = FluentArgs::new();
            args.set("group", i64::from(group));
            catalog.t_args("desktop-performance-cpu-group", &args)
        } else {
            catalog.t("desktop-performance-cpu")
        };
        let cpu_value = self.cpu_percent.map_or_else(
            || {
                if self.snapshot.is_none() || cpu.is_some() {
                    pending()
                } else {
                    unknown()
                }
            },
            |percent| format!("{percent}%"),
        );
        let memory = self.snapshot.and_then(|snapshot| snapshot.memory);
        let (memory_value, memory_percent) = memory.map_or_else(
            || {
                (
                    if self.snapshot.is_some() {
                        unknown()
                    } else {
                        pending()
                    },
                    None,
                )
            },
            |memory| {
                const GIB: f64 = 1_073_741_824.0;
                let mut args = FluentArgs::new();
                args.set("used", format!("{:.1}", memory.used_bytes as f64 / GIB));
                args.set("total", format!("{:.1}", memory.total_bytes as f64 / GIB));
                (
                    catalog.t_args("desktop-performance-memory-value", &args),
                    Some(
                        (100.0 * memory.used_bytes as f64 / memory.total_bytes as f64).round()
                            as u8,
                    ),
                )
            },
        );
        let process_count = self
            .snapshot
            .and_then(|snapshot| snapshot.process_count)
            .map_or_else(
                || {
                    if self.snapshot.is_some() {
                        unknown()
                    } else {
                        pending()
                    }
                },
                |count| count.to_string(),
            );
        div()
            .id("system-performance-view")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .bg(rgb(colors.background))
            .text_color(rgb(colors.foreground))
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                    cx.stop_propagation();
                }
            }))
            .child(metric(cpu_label, cpu_value, self.cpu_percent, &colors))
            .child(metric(
                catalog.t("desktop-performance-memory"),
                memory_value,
                memory_percent,
                &colors,
            ))
            .child(metric(
                catalog.t("desktop-performance-processes"),
                process_count,
                None,
                &colors,
            ))
    }
}

fn metric(
    label: String,
    value: String,
    percent: Option<u8>,
    colors: &CommandSurfaceTokens,
) -> AnyElement {
    let mut block = div().flex().flex_col().gap_2().child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().child(label))
            .child(div().text_size(px(18.)).child(value)),
    );
    if let Some(percent) = percent {
        block = block.child(
            div()
                .h(px(5.))
                .w_full()
                .rounded(px(3.))
                .bg(rgb(colors.border))
                .child(
                    div()
                        .h_full()
                        .w(relative(f32::from(percent) / 100.0))
                        .rounded(px(3.))
                        .bg(rgb(colors.foreground)),
                ),
        );
    }
    block.into_any_element()
}
