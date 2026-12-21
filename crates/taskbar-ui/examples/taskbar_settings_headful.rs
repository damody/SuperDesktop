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
use std::{cell::RefCell, path::PathBuf, process::ExitCode, rc::Rc, time::Duration};

use explorer_i18n::{AppLocale, Catalog};
use gpui::{
    App, AppContext, Bounds, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
    point, px, size,
};
use platform_win::common::{
    appearance::set_desktop_appearance_preferences, settings_file::NativeSettingsFileSystem,
    taskbar::promote_owned_popup_topmost, virtual_desktop::VirtualDesktopCapabilities,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use settings_store::{FixtureRootGuard, SettingsStore, SettingsV1};
use shell_core::WindowId;
use taskbar_ui::{
    PreviewCard, TaskFlyoutView, TaskViewEffect, TaskViewModel, TaskViewSurface,
    TaskbarContextView, TaskbarSettingsEffect, TaskbarSettingsView,
};

fn options(surface: &str, _cx: &App) -> WindowOptions {
    let width = match surface {
        "context" => 220.0,
        "preview" => 380.0,
        _ => 1100.0,
    };
    let height = match surface {
        "context" => 210.0,
        "preview" => 260.0,
        _ => 860.0,
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: surface != "preview",
        show: true,
        kind: if matches!(surface, "settings-keyboard" | "task-view") {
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

fn hwnd(window: &gpui::Window) -> Result<isize, &'static str> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| "gpui-window-handle")?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err("gpui-non-win32-hwnd");
    };
    Ok(handle.hwnd.get())
}

pub(super) fn main() -> ExitCode {
    let surface = std::env::args()
        .skip_while(|arg| arg != "--surface")
        .nth(1)
        .unwrap_or_else(|| "settings".into());
    let hold_ms = std::env::args()
        .skip_while(|arg| arg != "--hold-ms")
        .nth(1)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(4_000);
    let mut storage = std::env::args_os()
        .skip_while(|arg| arg != "--settings-dir")
        .nth(1)
        .map(|path| {
            let root =
                FixtureRootGuard::new(&PathBuf::from(path)).expect("isolated fixture directory");
            let target = root.root().join("settings.json");
            (SettingsStore::new(NativeSettingsFileSystem, root), target)
        });
    let settings = storage
        .as_mut()
        .map_or_else(SettingsV1::default, |(store, target)| {
            store.load(target).expect("load fixture settings").settings
        });
    let terminal = Rc::new(RefCell::new(false));
    let terminal_for_app = Rc::clone(&terminal);
    let platform = match gpui_windows::WindowsPlatform::new(false) {
        Ok(platform) => platform,
        Err(_) => return ExitCode::FAILURE,
    };
    gpui::Application::with_platform(Rc::new(platform))
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            let background = cx.background_executor().clone();
            let foreground = cx.foreground_executor().clone();
            let app = cx.to_async();
            if surface == "preview" {
                let Ok(handle) = cx.open_window(options(&surface, cx), move |window, cx| {
                    let destination_hwnd = hwnd(window).expect("preview hwnd");
                    promote_owned_popup_topmost(destination_hwnd).expect("topmost preview");
                    cx.new(move |cx| {
                        TaskFlyoutView::new(
                            vec![PreviewCard {
                                window_id: WindowId::new("headful-preview").unwrap(),
                                title: "SuperDesktop hover preview".into(),
                                minimized: false,
                                preview_available: false,
                                preview_source: None,
                                preview_width: 220,
                            }],
                            Rc::new(|_| {}),
                            Rc::new(|window, _| window.remove_window()),
                            Rc::new(|_, _| {}),
                            destination_hwnd,
                            false,
                            cx,
                        )
                    })
                }) else {
                    cx.quit();
                    return;
                };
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
            } else if surface == "context" {
                let Ok(handle) = cx.open_window(options(&surface, cx), move |window, cx| {
                    window.activate_window();
                    cx.new(move |cx| {
                        TaskbarContextView::new(
                            true,
                            settings_store::TaskbarSearchMode::Hidden,
                            true,
                            Rc::new(|_, _| {}),
                            Rc::new(|window, _| window.remove_window()),
                            window,
                            cx,
                        )
                    })
                }) else {
                    cx.quit();
                    return;
                };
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
            } else if surface == "task-view" {
                let catalog = Catalog::new(AppLocale::ZhTw);
                let editor = WindowId::new("fixture-editor").unwrap();
                let browser = WindowId::new("fixture-browser").unwrap();
                let mut model = TaskViewModel::new(VirtualDesktopCapabilities {
                    query_window: true,
                    move_window: true,
                    ..VirtualDesktopCapabilities::UNAVAILABLE
                });
                model.observed_membership(
                    [(1, vec![editor.clone()]), (2, vec![browser.clone()])]
                        .into_iter()
                        .collect(),
                    [
                        (editor, "Fixture Editor".into()),
                        (browser, "Fixture Browser".into()),
                    ]
                    .into_iter()
                    .collect(),
                    Some(1),
                    catalog,
                );
                let Ok(handle) = cx.open_window(options(&surface, cx), move |window, cx| {
                    window.set_window_title("SuperDesktop Task View Fixture");
                    window.activate_window();
                    cx.new(move |cx| {
                        TaskViewSurface::new(
                            model,
                            Rc::new(|effect| {
                                matches!(effect, TaskViewEffect::MoveWindow { desktop_id: 2, .. })
                            }),
                            Rc::new(|window, _| window.remove_window()),
                            catalog,
                            cx,
                        )
                    })
                }) else {
                    cx.quit();
                    return;
                };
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
            } else {
                set_desktop_appearance_preferences(
                    settings.theme,
                    settings.accessibility.high_contrast,
                );
                let live = Rc::new(RefCell::new(settings.clone()));
                let storage = Rc::new(RefCell::new(storage));
                let Ok(handle) = cx.open_window(options(&surface, cx), move |window, cx| {
                    if surface == "settings-keyboard" {
                        window.set_window_title("SuperDesktop Taskbar Settings Fixture");
                    }
                    window.activate_window();
                    cx.new(move |cx| {
                        TaskbarSettingsView::new(
                            settings,
                            Rc::new(move |effect, app| {
                                let mut next = live.borrow().clone();
                                if matches!(
                                    effect,
                                    TaskbarSettingsEffect::Save { .. }
                                        | TaskbarSettingsEffect::SaveAppearance { .. }
                                        | TaskbarSettingsEffect::SaveReduceMotion { .. }
                                        | TaskbarSettingsEffect::SaveLocale { .. }
                                ) {
                                    effect.apply_to(&mut next)?;
                                    if let Some((store, target)) = storage.borrow_mut().as_mut() {
                                        next = store
                                            .save(target, &next)
                                            .map_err(|error| format!("{error:?}"))?;
                                    } else {
                                        next.revision += 1;
                                    }
                                    if set_desktop_appearance_preferences(
                                        next.theme,
                                        next.accessibility.high_contrast,
                                    ) {
                                        app.refresh_windows();
                                    }
                                    *live.borrow_mut() = next.clone();
                                }
                                Ok(next)
                            }),
                            Rc::new(|window, _| window.remove_window()),
                            cx,
                        )
                    })
                }) else {
                    cx.quit();
                    return;
                };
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
            }
        });
    if *terminal.borrow() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
}
