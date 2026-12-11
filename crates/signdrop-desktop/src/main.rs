#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod image_util;
mod merge_ui;
mod merger;
mod stage;
mod wizard;

use std::backtrace::Backtrace;
use std::io::Write;

use app::{SignDropApp, bind_shortcuts};
use gpui_kit::*;
use signdrop_platform::{LocalStorage, terminate_other_instances};

fn install_crash_logger() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(storage) = LocalStorage::open_default() {
            let log_path = storage.root_dir().join("crash.log");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let bt = Backtrace::force_capture();
                let _ = writeln!(f, "=== SignDrop Panic ===\n{info}\nBacktrace:\n{bt}\n");
            }
        }
        default_hook(info);
    }));
}

fn main() {
    install_crash_logger();
    terminate_other_instances();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);

            let bounds = Bounds::centered(None, size(px(1220.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("SignDrop — 纯本地离线智能签名工具".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(900.0), px(600.0))),
                ..Default::default()
            };

            let task = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| SignDropApp::new(window, cx))
            });
            cx.spawn(async move |_| {
                if let Err(err) = task.await {
                    eprintln!("SignDrop failed to open window: {err:#}");
                }
            })
            .detach();
            cx.activate(true);
        });
}
