//! Native GPUI workspace.

pub mod dialogs;
pub mod grid;
pub mod inspector_panel;
pub mod pipeline_panel;
pub mod workspace;

gpui_kit::actions!(data_wrangler, [OpenFile, Undo, Redo]);
