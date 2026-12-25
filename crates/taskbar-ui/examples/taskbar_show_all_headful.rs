#![windows_subsystem = "windows"]

#[cfg(not(windows))]
fn main() {
    eprintln!("this example drives Windows-only evidence and is not available on this platform");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows_example::main()
}

#[cfg(windows)]
mod windows_example {
use std::{
    cell::RefCell, fmt, fs::OpenOptions, io::Write as _, path::PathBuf, process::ExitCode, rc::Rc,
    time::Duration,
};

use explorer_i18n::{AppLocale, Catalog};
use gpui::{
    App, AppContext, Bounds, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
    point, px, size,
};
use settings_store::{TaskbarAlignment, TaskbarSearchMode};
use shell_provider_protocol::{
    IconData, IconKey, InputProfile, InputStatus, NotificationIcon, NotificationSnapshot,
    RegisteredIcon, StatusAvailability, SystemStatusSnapshot,
};
use taskbar_ui::{
    AccessibleTask, CoreStatus, NotificationAreaModel, NotificationOverflowView, ProviderState,
    StatusRegion, SystemFlyoutKind, SystemFlyoutPresentation, SystemFlyoutTheme, SystemFlyoutView,
    TaskbarCallbacks, TaskbarLayout, TaskbarView, TestClock,
};

fn options(width: f32, height: f32, left: f32, top: f32, keyboard_fixture: bool) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: if keyboard_fixture {
            WindowKind::Normal
        } else {
            WindowKind::PopUp
        },
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn trace(log: &Option<PathBuf>, event: fmt::Arguments<'_>) {
    if let Some(path) = log {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(file, "{event}").unwrap();
    }
}

fn status() -> StatusRegion {
    StatusRegion::new(
        TestClock {
            year: 2026,
            month: 8,
            day: 19,
            hour: 16,
            minute: 20,
            second: 30,
        },
        Catalog::new(AppLocale::ZhTw),
        CoreStatus {
            network: ProviderState::Available("online".into()),
            volume: ProviderState::Available(40),
            muted: ProviderState::Available(false),
            input_language: ProviderState::Available("zh-TW".into()),
            battery: ProviderState::Unavailable("desktop"),
            notifications: ProviderState::Available(0),
        },
    )
}

fn registered_icon(id: u32) -> RegisteredIcon {
    RegisteredIcon {
        key: IconKey {
            client_id: "show-all-fixture".into(),
            icon_id: id,
        },
        generation: 1,
        icon: NotificationIcon {
            owner_id: "show-all-fixture".into(),
            icon_id: id,
            tooltip: format!("Fixture tray icon {id}"),
            visible: true,
            icon: Some(IconData {
                width: 1,
                height: 1,
                rgba: vec![40 * id as u8, 80, 220, 255],
            }),
        },
        always_visible: id == 1,
    }
}

fn panel_status() -> SystemStatusSnapshot {
    let profiles = [
        ("en", "en-US", "Fixture English"),
        ("zh", "zh-TW", "Fixture Chinese"),
    ]
    .into_iter()
    .map(|(id, language_tag, display_name)| InputProfile {
        id: id.into(),
        language_tag: language_tag.into(),
        display_name: display_name.into(),
        input_method_name: "Fixture keyboard".into(),
        kind: Default::default(),
        language_id: 0,
        tsf_class_id: None,
        tsf_profile_id: None,
        hkl: None,
    })
    .collect();
    SystemStatusSnapshot {
        host_generation: 1,
        snapshot_generation: 1,
        network: StatusAvailability::NotPresent,
        audio: StatusAvailability::NotPresent,
        power: StatusAvailability::NotPresent,
        clock: StatusAvailability::NotPresent,
        input: StatusAvailability::Available(InputStatus {
            active_profile_id: "en".into(),
            profiles,
        }),
        overflowed: false,
    }
}

fn open_panel(app: &mut App, kind: SystemFlyoutKind, log: Option<PathBuf>) {
    app.open_window(options(440., 620., 510., 110., true), move |window, cx| {
        window.set_window_title(&format!("SuperDesktop {kind:?} Panel Fixture"));
        window.activate_window();
        let settings_log = log.clone();
        cx.new(move |cx| {
            SystemFlyoutView::new(
                kind,
                Some(panel_status()),
                status(),
                None,
                SystemFlyoutPresentation::new(
                    SystemFlyoutTheme::Light,
                    Catalog::new(AppLocale::En),
                ),
                Rc::new(move |action, _| trace(&log, format_args!("status {action:?}"))),
                Rc::new(move |page| trace(&settings_log, format_args!("settings {page:?} {}", page.uri()))),
                Rc::new(|_, _| Err("fixture has no notification provider".into())),
                Rc::new(|window, _| window.remove_window()),
                window,
                cx,
            )
        })
    })
    .expect("open system flyout fixture");
}

pub(super) fn main() -> ExitCode {
    let mode = std::env::args()
        .skip_while(|argument| argument != "--mode")
        .nth(1)
        .unwrap_or_else(|| "empty".into());
    let hold_ms = std::env::args()
        .skip_while(|argument| argument != "--hold-ms")
        .nth(1)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30_000);
    let event_log = std::env::args_os()
        .skip_while(|argument| argument != "--event-log")
        .nth(1)
        .map(PathBuf::from);
    let keyboard_fixture = event_log.is_some();
    let panels_fixture = mode == "panels";
    let terminal = Rc::new(RefCell::new(false));
    let terminal_for_app = Rc::clone(&terminal);
    let platform = match gpui_windows::WindowsPlatform::new(false) {
        Ok(platform) => platform,
        Err(_) => return ExitCode::FAILURE,
    };
    gpui::Application::with_platform(Rc::new(platform))
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            let popup_slot = Rc::new(RefCell::new(
                None::<gpui::WindowHandle<NotificationOverflowView>>,
            ));
            let popup_for_callback = Rc::clone(&popup_slot);
            let start_log = event_log.clone();
            let desktop_log = event_log.clone();
            let task_log = event_log.clone();
            let context_log = event_log.clone();
            let flyout_log = event_log.clone();
            let callbacks = TaskbarCallbacks {
                reorder_task: None,
                task_gesture: None,
                start_context: None,
                start: Rc::new(move |invocation, _| {
                    trace(&start_log, format_args!("start {invocation:?}"))
                }),
                show_desktop: Rc::new(move |_| trace(&desktop_log, format_args!("show desktop"))),
                task_view: Rc::new(|_| {}),
                task: Rc::new(move |id, active, minimized, _| {
                    trace(&task_log, format_args!("task {id} {active} {minimized}"));
                }),
                launch_task: Rc::new(|_, _| {}),
                open_task_files: None,
                task_hover: Rc::new(|_, _, _| {}),
                task_context: Rc::new(move |id, _| {
                    trace(&context_log, format_args!("task context {id}"))
                }),
                taskbar_context: Rc::new(|_, _| {}),
                resize_rows: Rc::new(|_, _, _| false),
                notification: Rc::new(|_, _| {}),
                notification_overflow: Rc::new(move |nodes, app| {
                    trace(&event_log, format_args!("overflow {}", nodes.len()));
                    if let Some(open) = popup_for_callback.borrow_mut().take() {
                        let _ = open.update(app, |_, window, _| window.remove_window());
                        return;
                    }
                    let dismiss_slot = Rc::clone(&popup_for_callback);
                    let log = event_log.clone();
                    let opened = app.open_window(
                        options(344.0, 72.0, 520.0, 380.0, keyboard_fixture),
                        move |window, cx| {
                            if keyboard_fixture {
                                window.set_window_title("SuperDesktop Tray Icons Fixture");
                            }
                            window.activate_window();
                            let dismiss_slot = Rc::clone(&dismiss_slot);
                            cx.new(move |cx| {
                                NotificationOverflowView::new(
                                    nodes,
                                    Rc::new(move |key, kind| {
                                        trace(&log, format_args!("icon {} {kind:?}", key.icon_id));
                                    }),
                                    Rc::new(move |window, _| {
                                        window.remove_window();
                                        *dismiss_slot.borrow_mut() = None;
                                    }),
                                    window,
                                    cx,
                                )
                            })
                        },
                    );
                    if let Ok(handle) = opened {
                        *popup_for_callback.borrow_mut() = Some(handle);
                    }
                }),
                system_status: Rc::new(|_, _| {}),
                system_flyout: Rc::new(move |kind, app| {
                    trace(&flyout_log, format_args!("flyout {kind:?}"));
                    if panels_fixture {
                        open_panel(app, kind, flyout_log.clone());
                    }
                }),
                system_context: Rc::new(|_, _, _| {}),
                area_gesture: None,
                rendered: Rc::new(|| {}),
            };
            let mut notification_area = NotificationAreaModel::default();
            let status_fixture = mode == "status";
            let icons = if mode == "populated" {
                vec![registered_icon(1), registered_icon(2), registered_icon(3)]
            } else {
                Vec::new()
            };
            let _ = notification_area.apply_snapshot(
                NotificationSnapshot {
                    generation: 1,
                    icons,
                    notifications: Vec::new(),
                    windows_events: Default::default(),
                },
                1,
            );
            let opened = cx.open_window(
                options(900.0, 80.0, 200.0, 700.0, keyboard_fixture),
                move |window, cx| {
                    if keyboard_fixture {
                        window.set_window_title("SuperDesktop Notification Area Fixture");
                    }
                    cx.new(move |_| TaskbarView {
                        accessible_root_name: "Show all tray icons fixture".into(),
                        layout: TaskbarLayout::calculate(1, 96, 900.0, &[], &[]),
                        tasks: if status_fixture {
                            vec![AccessibleTask {
                                pinned_application: None,
                                launch_target: None,
                                stable_id: "fixture-task".into(),
                                name: "Fixture Task".into(),
                                icon: None,
                                role: "button",
                                active: false,
                                minimized: false,
                                attention: false,
                                group_size: 1,
                                available: true,
                                actions: Vec::new(),
                            }]
                        } else {
                            Vec::new()
                        },
                        status: status(),
                        system_snapshot: None,
                        system_flyout: None,
                        notification_area,
                        overlays: Default::default(),
                        reduce_motion: std::env::var("SUPERDESKTOP_REDUCED_MOTION").as_deref() == Ok("1"),
                        show_labels: false,
                        search_mode: if status_fixture {
                            TaskbarSearchMode::Icon
                        } else {
                            TaskbarSearchMode::Hidden
                        },
                        show_task_view: false,
                        alignment: TaskbarAlignment::Left,
                        locked: true,
                        tweaks: Default::default(),
                        last_wheel: Default::default(),
                        callbacks: Some(callbacks),
                        keyboard_focus: None,
                        resize_subscription: None,
                    })
                },
            );
            let Ok(handle) = opened else {
                cx.quit();
                return;
            };
            let background = cx.background_executor().clone();
            let foreground = cx.foreground_executor().clone();
            let app = cx.to_async();
            foreground
                .spawn(async move {
                    background.timer(Duration::from_millis(hold_ms)).await;
                    app.update(|app| {
                        let _ = handle.update(app, |_, window, _| window.remove_window());
                        *terminal_for_app.borrow_mut() = true;
                        app.quit();
                    });
                })
                .detach();
        });
    if *terminal.borrow() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
}
