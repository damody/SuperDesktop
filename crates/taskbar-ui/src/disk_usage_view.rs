use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use explorer_i18n::{Catalog, FluentArgs};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Pixels, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Task, Window, div, px, rgb,
};
use platform_win::common::disk_usage::{DiskCapacity, FixedVolume, read_fixed_volumes};

use crate::{
    process_memory_view::performance_button, start::desktop_scrollbar,
    system_performance::performance_metric, taskbar_settings::CommandSurfaceTokens,
};

pub type OpenDiskRoot = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

pub(crate) struct DiskUsageView {
    catalog: Catalog,
    open_root: OpenDiskRoot,
    volumes: Option<Vec<FixedVolume>>,
    refreshing: Option<Task<()>>,
    rejected: Option<PathBuf>,
    opening: bool,
    scroll: ScrollHandle,
    drag: Rc<Cell<Option<Pixels>>>,
}

impl DiskUsageView {
    pub(crate) fn new(catalog: Catalog, open_root: OpenDiskRoot, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            catalog,
            open_root,
            volumes: None,
            refreshing: None,
            rejected: None,
            opening: false,
            scroll: ScrollHandle::new(),
            drag: Rc::new(Cell::new(None)),
        };
        view.refresh(cx);
        view
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing.is_some() {
            return;
        }
        self.rejected = None;
        self.refreshing = Some(cx.spawn(async |view, cx| {
            let volumes = cx
                .background_executor()
                .spawn(async { read_fixed_volumes().ok() })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.volumes = volumes;
                view.refreshing = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.opening {
            return;
        }
        self.opening = true;
        self.rejected = None;
        cx.notify();
        let open_root = Arc::clone(&self.open_root);
        cx.spawn(async move |view, cx| {
            let (root, launched) = cx
                .background_executor()
                .spawn(async move {
                    let launched = open_root(&root);
                    (root, launched)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.opening = false;
                view.rejected = (!launched).then_some(root);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn has_capacity(&self) -> bool {
        self.volumes
            .as_ref()
            .is_some_and(|volumes| volumes.iter().any(|volume| volume.capacity.is_some()))
    }
}

fn capacity_label(catalog: Catalog, capacity: DiskCapacity) -> String {
    const GIB: f64 = 1_073_741_824.0;
    let mut args = FluentArgs::new();
    args.set(
        "available",
        format!("{:.1}", capacity.available_bytes() as f64 / GIB),
    );
    args.set(
        "total",
        format!("{:.1}", capacity.total_bytes() as f64 / GIB),
    );
    catalog.t_args("desktop-performance-disk-capacity", &args)
}

impl Render for DiskUsageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = CommandSurfaceTokens::current(window);
        let catalog = self.catalog;
        let mut details = div()
            .id("fixed-disk-rows")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .scrollbar_width(px(16.))
            .track_scroll(&self.scroll);
        if let Some(volumes) = self.volumes.as_ref() {
            if volumes.is_empty() {
                details = details.child(catalog.t("desktop-performance-disk-none"));
            }
            for volume in volumes {
                let root = volume.root.clone();
                let path_text = root.display().to_string();
                let title = volume.label.as_ref().map_or_else(
                    || path_text.clone(),
                    |label| format!("{label} ({path_text})"),
                );
                let mut args = FluentArgs::new();
                args.set("drive", path_text.clone());
                let accessible_open = catalog.t_args("desktop-performance-open-disk-label", &args);
                let (capacity, used) = volume.capacity.map_or_else(
                    || (catalog.t("desktop-performance-unavailable"), None),
                    |capacity| {
                        (
                            capacity_label(catalog, capacity),
                            Some(capacity.used_percent()),
                        )
                    },
                );
                let open = performance_button(
                    "open-volume",
                    catalog.t("desktop-performance-open-disk"),
                    false,
                    &tokens,
                )
                .aria_label(accessible_open)
                .on_click(cx.listener(move |view, _, _, cx| view.open(root.clone(), cx)));
                details = details.child(
                    div()
                        .id(path_text)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .border_b_1()
                        .border_color(rgb(tokens.border))
                        .child(performance_metric(title, capacity, used, &tokens))
                        .child(div().flex().justify_end().child(open)),
                );
            }
        } else {
            details = details.child(catalog.t(if self.refreshing.is_some() {
                "desktop-performance-sampling"
            } else {
                "desktop-performance-disk-unavailable"
            }));
        }
        let mut content = div()
            .size_full()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div().flex().justify_end().child(
                    performance_button(
                        "disk-refresh",
                        catalog.t("desktop-performance-refresh"),
                        false,
                        &tokens,
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(details)
                    .child(desktop_scrollbar(
                        &self.scroll,
                        &self.drag,
                        tokens.background,
                        tokens.foreground,
                    )),
            );
        if let Some(path) = self.rejected.as_ref() {
            let mut args = FluentArgs::new();
            args.set("drive", path.display().to_string());
            content = content.child(catalog.t_args("desktop-performance-open-disk-failed", &args));
        }
        content
    }
}
