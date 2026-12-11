#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod image_util;
mod stage;
mod wizard;

use app::{SignDropApp, bind_shortcuts};
use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            bind_shortcuts(cx);

            let bounds = Bounds::centered(None, size(px(1220.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("SignDrop 贴签 — 纯本地离线智能签名工具".into()),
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
