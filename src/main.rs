//! Native desktop entry point for Data Wrangler.

use data_wrangler::ui::workspace::AppWorkspace;
use data_wrangler::ui::{OpenFile, Redo, Undo};
use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);

            let (open, undo, redo) = if cfg!(target_os = "macos") {
                ("cmd-o", "cmd-z", "cmd-shift-z")
            } else {
                ("ctrl-o", "ctrl-z", "ctrl-shift-z")
            };
            cx.bind_keys([
                KeyBinding::new(open, OpenFile, Some("Workspace")),
                KeyBinding::new(undo, Undo, Some("Workspace")),
                KeyBinding::new(redo, Redo, Some("Workspace")),
            ]);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Data Wrangler".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(960.), px(600.))),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| AppWorkspace::new(window, cx))
            })
            .expect("failed to open the Data Wrangler window");
        });
}
