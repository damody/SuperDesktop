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
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{
    App, AppContext, Application, Bounds, Context, IntoElement, PathBuilder, Render, Window,
    WindowBounds, WindowOptions, canvas, div, point, prelude::*, px, rgb, size,
};

struct RenderErrors(Mutex<Vec<String>>);
static DIRECT3D_STARTED: AtomicBool = AtomicBool::new(false);

impl log::Log for RenderErrors {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() == log::Level::Error
            || (metadata.level() == log::Level::Info
                && metadata.target() == "gpui_windows::directx_devices")
    }

    fn log(&self, record: &log::Record<'_>) {
        if record.level() == log::Level::Error {
            let message = record.args().to_string();
            // A desktop that is not accepting input cannot read the system pointer.
            if !(message.starts_with("unable to get cursor position")
                && message.contains("0x80070005"))
            {
                self.0.lock().unwrap().push(message);
            }
        } else if self.enabled(record.metadata())
            && record
                .args()
                .to_string()
                .starts_with("Created device with Direct3D")
        {
            DIRECT3D_STARTED.store(true, Ordering::Relaxed);
        }
    }

    fn flush(&self) {}
}

static RENDER_ERRORS: RenderErrors = RenderErrors(Mutex::new(Vec::new()));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SceneContent {
    Solid,
    Path,
    PathAndBlur,
    Blur,
}

#[derive(Clone, Copy)]
struct Paint {
    content: SceneContent,
    width: f32,
    height: f32,
}

struct RenderTargetView {
    content: SceneContent,
    last_paint: Rc<Cell<Option<Paint>>>,
}

impl Render for RenderTargetView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let content = self.content;
        let painted = Rc::clone(&self.last_paint);
        div()
            .size_full()
            .relative()
            .bg(rgb(0x223355))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        if matches!(content, SceneContent::Path | SceneContent::PathAndBlur) {
                            let mut triangle = PathBuilder::fill();
                            triangle.move_to(bounds.origin + point(px(30.), px(24.)));
                            triangle.line_to(bounds.origin + point(px(150.), px(24.)));
                            triangle.line_to(bounds.origin + point(px(92.), px(130.)));
                            triangle.close();
                            window.paint_path(
                                triangle.build().expect("nondegenerate triangle"),
                                rgb(0x00ff20),
                            );
                        }
                        painted.set(Some(Paint {
                            content,
                            width: bounds.size.width.into(),
                            height: bounds.size.height.into(),
                        }));
                    },
                )
                .size_full(),
            )
            .when(
                matches!(content, SceneContent::Blur | SceneContent::PathAndBlur),
                |root| {
                    root.child(
                        div()
                            .absolute()
                            .left(px(70.))
                            .top(px(35.))
                            .w(px(150.))
                            .h(px(110.))
                            .rounded(px(10.))
                            .backdrop_blur(px(8.))
                            .child(
                                div().size_full().blur(px(4.)).child(
                                    div().w(px(88.)).h(px(72.)).bg(rgb(0xff5220)).blur(px(2.)),
                                ),
                            ),
                    )
                },
            )
    }
}

fn write_report(path: &Path, result: Result<Vec<String>, String>) {
    let message = match result {
        Ok(observations) => format!("ok\n{}", observations.join("\n")),
        Err(error) => format!("error\n{error}"),
    };
    fs::write(path, message).expect("write renderer report");
}

fn run(report: PathBuf) -> Result<(), String> {
    log::set_logger(&RENDER_ERRORS).map_err(|error| error.to_string())?;
    log::set_max_level(log::LevelFilter::Info);
    let platform = gpui_windows::WindowsPlatform::new(false).map_err(|error| error.to_string())?;
    if !DIRECT3D_STARTED.load(Ordering::Relaxed) {
        return Err("The fixture did not start the Direct3D renderer".to_owned());
    }
    Application::with_platform(Rc::new(platform))
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |app: &mut App| {
            let painted = Rc::new(Cell::new(None));
            let opened = app.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: point(px(60.), px(60.)),
                        size: size(px(420.), px(320.)),
                    })),
                    ..Default::default()
                },
                |_, app| {
                    app.new(|_| RenderTargetView {
                        content: SceneContent::Solid,
                        last_paint: Rc::clone(&painted),
                    })
                },
            );
            let handle = match opened {
                Ok(handle) => handle,
                Err(error) => {
                    write_report(&report, Err(error.to_string()));
                    app.quit();
                    return;
                }
            };
            let background = app.background_executor().clone();
            let foreground = app.foreground_executor().clone();
            let async_app = app.to_async();
            foreground
                .spawn(async move {
                    let check = async {
                        let stages = [
                            (SceneContent::Solid, None),
                            (SceneContent::Path, None),
                            (SceneContent::PathAndBlur, None),
                            (SceneContent::PathAndBlur, Some(size(px(560.), px(420.)))),
                            (SceneContent::Solid, Some(size(px(480.), px(360.)))),
                            (SceneContent::Blur, None),
                        ];
                        let mut observations = Vec::new();
                        for (content, resize) in stages {
                            painted.set(None);
                            async_app
                                .update(|app| {
                                    handle.update(app, |view, window, cx| {
                                        view.content = content;
                                        if let Some(size) = resize {
                                            window.resize(size);
                                        }
                                        cx.notify();
                                    })
                                })
                                .map_err(|error| error.to_string())?;

                            let mut confirmed = None;
                            for _ in 0..60 {
                                background.timer(Duration::from_millis(25)).await;
                                if let Some(paint) = painted.get()
                                    && paint.content == content
                                    && resize.is_none_or(|size| {
                                        (f32::from(size.width) - paint.width).abs() <= 1.0
                                            && (f32::from(size.height) - paint.height).abs() <= 1.0
                                    })
                                {
                                    confirmed = Some(paint);
                                    break;
                                }
                            }
                            let paint = confirmed.ok_or_else(|| {
                                format!("{content:?} did not paint at its expected size")
                            })?;
                            let errors = RENDER_ERRORS.0.lock().unwrap();
                            if !errors.is_empty() {
                                return Err(errors.join("\n"));
                            }
                            observations
                                .push(format!("{content:?} {}x{}", paint.width, paint.height));
                        }
                        Ok(observations)
                    }
                    .await;
                    async_app.update(|app| {
                        let _ = handle.update(app, |_, window, _| window.remove_window());
                        write_report(&report, check);
                        app.quit();
                    });
                })
                .detach();
        });
    Ok(())
}

pub(super) fn main() -> ExitCode {
    let Some(report) = std::env::args_os().nth(1).map(PathBuf::from) else {
        return ExitCode::FAILURE;
    };
    let panic_report = report.clone();
    std::panic::set_hook(Box::new(move |panic| {
        let _ = fs::write(&panic_report, format!("error\n{panic}"));
    }));
    match run(report.clone()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_report(&report, Err(error));
            ExitCode::FAILURE
        }
    }
}
}
