//! Native desktop entry point for Vannus.

use gpui_kit::*;
use vannus::ui::workspace::AppWorkspace;
use vannus::ui::{OpenFile, Redo, Undo};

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
                    title: Some("Vannus".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(960.), px(600.))),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| AppWorkspace::new(window, cx))
            })
            .expect("failed to open the Vannus window");
        });
}
