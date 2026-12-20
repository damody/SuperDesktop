use std::{cell::Cell, rc::Rc, sync::Arc};

use explorer_i18n::{Catalog, FluentArgs};
use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement, Pixels, Render,
    Stateful, StatefulInteractiveElement, Styled, Task, UniformListScrollHandle, Window, div,
    point, px, rgb, uniform_list,
};
use platform_win::common::system_performance::{ProcessMemoryRow, read_process_memory};

use crate::{start::desktop_scrollbar, taskbar_settings::CommandSurfaceTokens};

struct ProcessRows {
    all: ProcessScope,
    related: ProcessScope,
}

impl ProcessRows {
    fn from_snapshot(all: Vec<ProcessMemoryRow>) -> Self {
        let related = all
            .iter()
            .filter(|row| is_superdesktop_process(&row.image_name))
            .cloned()
            .collect();
        Self {
            all: ProcessScope::new(all),
            related: ProcessScope::new(related),
        }
    }
}

struct ProcessScope {
    rows: Arc<[ProcessMemoryRow]>,
    measured: usize,
    private_bytes: u128,
}

impl ProcessScope {
    fn new(rows: Vec<ProcessMemoryRow>) -> Self {
        let mut measured = 0;
        let mut private_bytes = 0;
        for memory in rows.iter().filter_map(|row| row.memory) {
            measured += 1;
            private_bytes += u128::from(memory.private_bytes);
        }
        Self { rows: rows.into(), measured, private_bytes }
    }

    fn summary(&self, catalog: Catalog) -> String {
        let private = if self.measured == 0 {
            catalog.t("desktop-performance-unavailable")
        } else {
            format!("{:.1} MiB", self.private_bytes as f64 / 1_048_576.0)
        };
        let mut args = FluentArgs::new();
        args.set("private", private);
        args.set("measured", self.measured as i64);
        args.set("total", self.rows.len() as i64);
        catalog.t_args("desktop-performance-process-memory-summary", &args)
    }
}

pub(crate) struct ProcessMemoryView {
    catalog: Catalog,
    rows: Option<ProcessRows>,
    refreshing: Option<Task<()>>,
    related_only: bool,
    scroll: UniformListScrollHandle,
    drag: Rc<Cell<Option<Pixels>>>,
}

impl ProcessMemoryView {
    pub(crate) fn new(catalog: Catalog, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            catalog,
            rows: None,
            refreshing: None,
            related_only: true,
            scroll: UniformListScrollHandle::new(),
            drag: Rc::new(Cell::new(None)),
        };
        view.refresh(cx);
        view
    }

    pub(crate) fn has_current_process(&self) -> bool {
        self.rows.as_ref().is_some_and(|rows| {
            rows.related.rows.iter().any(|row| {
                row.process_id == std::process::id()
                    && row.memory.is_some_and(|memory| memory.private_bytes > 0)
            })
        })
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing.is_some() {
            return;
        }
        self.refreshing = Some(cx.spawn(async move |view, cx| {
            let rows = cx
                .background_executor()
                .spawn(async { read_process_memory().ok().map(ProcessRows::from_snapshot) })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.rows = rows;
                view.refreshing = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_scope(&mut self, related_only: bool, cx: &mut Context<Self>) {
        if self.related_only != related_only {
            self.related_only = related_only;
            self.scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.), px(0.)));
            self.drag.set(None);
            cx.notify();
        }
    }
}

impl Render for ProcessMemoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let catalog = self.catalog;
        let colors = CommandSurfaceTokens::current(window);
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                performance_button(
                    "process-related",
                    catalog.t("desktop-performance-related-processes"),
                    self.related_only,
                    &colors,
                )
                .on_click(cx.listener(|view, _, _, cx| view.select_scope(true, cx))),
            )
            .child(
                performance_button(
                    "process-all",
                    catalog.t("desktop-performance-all-processes"),
                    !self.related_only,
                    &colors,
                )
                .on_click(cx.listener(|view, _, _, cx| view.select_scope(false, cx))),
            )
            .child(
                performance_button(
                    "process-refresh",
                    catalog.t("desktop-performance-refresh"),
                    false,
                    &colors,
                )
                .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
            );
        let selected_scope = self.rows.as_ref().map(|rows| {
            if self.related_only {
                &rows.related
            } else {
                &rows.all
            }
        });
        let content: AnyElement = match selected_scope {
            Some(scope) if !scope.rows.is_empty() => {
                let scrollbar = self.scroll.0.borrow().base_handle.clone();
                let unavailable = catalog.t("desktop-performance-unavailable");
                let summary = scope.summary(catalog);
                let rows = Arc::clone(&scope.rows);
                let row_count = rows.len();
                let list = uniform_list("process-memory-rows", row_count, move |range, _, _| {
                    range
                        .map(|index| {
                            let row = &rows[index];
                            let private = row.memory.map(|memory| memory.private_bytes);
                            let working = row.memory.map(|memory| memory.working_set_bytes);
                            let value = |bytes: Option<u64>| {
                                bytes.map_or_else(
                                    || unavailable.clone(),
                                    |bytes| format!("{:.1}", bytes as f64 / 1_048_576.0),
                                )
                            };
                            table_row(
                                row.image_name.clone(),
                                row.process_id.to_string(),
                                value(private),
                                value(working),
                            )
                            .border_b_1()
                            .border_color(rgb(colors.border))
                        })
                        .collect()
                })
                .flex_1()
                .min_h_0()
                .pr(px(16.))
                .track_scroll(&self.scroll);
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("process-memory-summary")
                            .role(gpui::Role::Status)
                            .aria_label(summary.clone())
                            .pb_2()
                            .child(summary),
                    )
                    .child(
                        table_row(
                            catalog.t("desktop-performance-image-name"),
                            catalog.t("desktop-performance-pid"),
                            catalog.t("desktop-performance-private-mib"),
                            catalog.t("desktop-performance-working-set-mib"),
                        )
                        .pr(px(22.))
                        .bg(rgb(colors.border)),
                    )
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(list)
                            .child(desktop_scrollbar(
                                &scrollbar,
                                &self.drag,
                                colors.background,
                                colors.foreground,
                            )),
                    )
                    .into_any_element()
            }
            Some(_) => div()
                .child(catalog.t("desktop-performance-empty-processes"))
                .into_any_element(),
            None if self.refreshing.is_some() => div()
                .child(catalog.t("desktop-performance-sampling"))
                .into_any_element(),
            None => div()
                .child(catalog.t("desktop-performance-process-memory-unavailable"))
                .into_any_element(),
        };
        div()
            .size_full()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .child(toolbar)
            .child(content)
    }
}

fn table_row(image: String, pid: String, private: String, working: String) -> Div {
    let number = |value| {
        div()
            .w(px(112.))
            .flex_none()
            .text_right()
            .truncate()
            .child(value)
    };
    div()
        .h(px(34.))
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .child(div().flex_1().min_w_0().truncate().child(image))
        .child(div().w(px(58.)).flex_none().text_right().child(pid))
        .child(number(private))
        .child(number(working))
}

pub(crate) fn performance_button(
    id: &'static str,
    title: String,
    selected: bool,
    colors: &CommandSurfaceTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(title.clone())
        .tab_index(0)
        .cursor_pointer()
        .px_3()
        .py_1()
        .rounded(px(5.))
        .border_1()
        .border_color(rgb(colors.border))
        .bg(rgb(if selected {
            colors.selected
        } else {
            colors.background
        }))
        .text_color(rgb(if selected {
            colors.selected_foreground
        } else {
            colors.foreground
        }))
        .child(title)
}

fn is_superdesktop_process(image: &str) -> bool {
    [
        "superdesktop-app.exe",
        "superdesktop-guardian.exe",
        "shell-provider-host.exe",
        "notification-area-host.exe",
        "system-status-host.exe",
        "taskbar-state-host.exe",
        "SuperExplorer.exe",
        "explorer-extension-broker.exe",
        "explorer-extension-worker.exe",
        "superexplorer-mft-service.exe",
        "superexplorer-mft-helper.exe",
        "superexplorer-shell-reveal.exe",
        "superexplorer-indexed-search.exe",
        "superdesktop-indexed-search.exe",
    ]
    .iter()
    .any(|known| known.eq_ignore_ascii_case(image))
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_i18n::AppLocale;
    use platform_win::common::system_performance::ProcessMemory;

    fn process(process_id: u32, image_name: &str, private_mib: Option<u64>) -> ProcessMemoryRow {
        ProcessMemoryRow {
            process_id,
            image_name: image_name.into(),
            memory: private_mib.map(|private_mib| ProcessMemory {
                private_bytes: private_mib << 20,
                working_set_bytes: 100 << 20,
            }),
        }
    }

    #[test]
    fn process_filter_matches_application_helpers_by_full_image_name() {
        assert!(is_superdesktop_process("EXPLORER-EXTENSION-BROKER.EXE"));
        assert!(is_superdesktop_process("superdesktop-app.exe"));
        assert!(!is_superdesktop_process("explorer.exe"));
        assert!(!is_superdesktop_process("unrelated-superdesktop-app.exe"));
    }

    #[test]
    fn process_scope_totals_count_brokers_and_show_incomplete_coverage() {
        let snapshot = ProcessRows::from_snapshot(vec![
            process(1, "other.exe", Some(600)),
            process(2, "SuperExplorer.exe", Some(20)),
            process(3, "explorer-extension-broker.exe", Some(10)),
            process(4, "explorer-extension-broker.exe", Some(8)),
            process(5, "system-status-host.exe", None),
        ]);
        assert_eq!(snapshot.all.private_bytes, 638 << 20);
        assert_eq!(snapshot.all.measured, 4);
        assert_eq!(snapshot.related.private_bytes, 38 << 20);
        assert_eq!(snapshot.related.measured, 3);
        assert_eq!(snapshot.related.rows.len(), 4);
        let zh = snapshot.related.summary(Catalog::new(AppLocale::ZhTw));
        assert!(zh.contains("私有配置合計") && zh.contains("38.0 MiB"));
        let en = snapshot.all.summary(Catalog::new(AppLocale::En));
        assert!(en.contains("processes measured") && en.contains("638.0 MiB"));
    }

    #[test]
    fn unreadable_scope_does_not_report_zero_memory() {
        let scope = ProcessScope::new(vec![process(1, "other.exe", None)]);
        let summary = scope.summary(Catalog::new(AppLocale::En));
        assert_eq!(scope.measured, 0);
        assert!(summary.contains("Unavailable"));
        assert!(!summary.contains("0.0 MiB"));
    }
}
