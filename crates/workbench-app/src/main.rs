//! The workbench desktop app: threads on the left, the selected thread in the middle, its live events on the right.
//! It talks to the same daemon as `wb`, over the same API.

mod bridge;
mod brief;
mod look;
mod view;

use gpui_kit::*;

fn main() {
    let config = workbench::config::Config::load().expect("reading the workbench config");
    // `wb-app thr_…` or `wb-app solea://thread/thr_…` opens on that thread.
    let open = std::env::args()
        .nth(1)
        .map(|arg| arg.rsplit('/').next().unwrap_or(&arg).to_string());
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // The skin, fonts and layout from config.yaml's `app:` section, kept live.
            look::init(config.home.clone(), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1440.), px(900.)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Workbench".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| view::Workbench::new(config, open.clone(), window, cx))
            })
            .detach_and_log_err(cx);
        });
}
