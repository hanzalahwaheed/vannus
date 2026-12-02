//! Main workspace view.
//!
//! The view owns [`WorkspaceState`] and renders the toolbar, the resizable
//! three-pane body and the status bar. All controls call the same state methods
//! as the global keybindings.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::table::{DataTable, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, h_flex, h_resizable, resizable_panel, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::TransformStep;
use crate::state::{WorkspaceSnapshot, WorkspaceState};
use crate::ui::dialogs::{filter_dialog, group_dialog, rename_cast};
use crate::ui::grid::PolarsTableDelegate;
use crate::ui::{OpenFile, Redo, Undo, inspector_panel, pipeline_panel};

/// The Data Wrangler workspace.
pub struct AppWorkspace {
    state: Entity<WorkspaceState>,
    table: Entity<TableState<PolarsTableDelegate>>,
    grid_revision: u64,
    grid_exact_count: Option<usize>,
    grid_has_frame: bool,
    focus_handle: FocusHandle,
    _state_subscription: Subscription,
    _table_subscription: Subscription,
}

impl AppWorkspace {
    /// Build the workspace and focus it so keybindings work immediately.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|_| WorkspaceState::new());
        let delegate = PolarsTableDelegate::new(state.downgrade(), cx.entity().downgrade());
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .sortable(true)
                .col_movable(false)
        });
        let focus_handle = cx.focus_handle();
        let state_subscription = cx.observe(&state, |this, _, cx| this.sync_grid(cx));
        let table_subscription = cx.observe(&table, |_, _, cx| cx.notify());

        window.focus(&focus_handle, cx);

        Self {
            state,
            table,
            grid_revision: 0,
            grid_exact_count: None,
            grid_has_frame: false,
            focus_handle,
            _state_subscription: state_subscription,
            _table_subscription: table_subscription,
        }
    }

    /// Bring the grid in line with the latest workspace state.
    fn sync_grid(&mut self, cx: &mut Context<Self>) {
        let snapshot = self.state.read(cx).grid_snapshot();
        let frame_present = snapshot.frame.is_some();
        let needs_reset =
            snapshot.revision != self.grid_revision || (frame_present && !self.grid_has_frame);

        if needs_reset {
            self.grid_revision = snapshot.revision;
            self.grid_exact_count = snapshot.exact_row_count;
            self.grid_has_frame = frame_present;

            self.table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .reset(snapshot.frame, snapshot.schema, cx);
                table.refresh(cx);
                cx.notify();
            });
        } else if snapshot.exact_row_count != self.grid_exact_count {
            self.grid_exact_count = snapshot.exact_row_count;

            self.table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .apply_exact_row_count(snapshot.exact_row_count);
                table.refresh(cx);
                cx.notify();
            });
        }

        cx.notify();
    }

    fn open_file(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.open_file(cx));
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.undo(window, cx);
        });
    }

    fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.redo(window, cx);
        });
    }

    /// Append a transform step to the applied history.
    pub(crate) fn add_step(
        &mut self,
        step: TransformStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.add_step(step, window, cx);
        });
    }

    /// Enable or disable one applied step.
    pub(crate) fn toggle_step(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.toggle_step(index, window, cx);
        });
    }

    /// Remove one applied step.
    pub(crate) fn delete_step(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.delete_step(index, window, cx);
        });
    }

    /// Move one applied step to another applied position.
    pub(crate) fn move_step(
        &mut self,
        from: usize,
        to: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.move_step(from, to, window, cx);
        });
    }

    /// Remove one column.
    pub(crate) fn drop_column(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_step(TransformStep::drop_column(column), window, cx);
    }

    /// Remove duplicate rows across all columns.
    fn deduplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_step(TransformStep::drop_duplicates(None), window, cx);
    }

    /// Select a column in the inspector.
    pub(crate) fn inspect_column(&mut self, column: String, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.select_column(Some(column), cx);
        });
    }

    /// Export the active result to a user-chosen CSV or Parquet file.
    fn export_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.export_active(window, cx);
        });
    }

    /// Copy a Python Polars script for the enabled steps.
    fn copy_python_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.copy_python_code(window, cx);
        });
    }

    fn schema_columns(&self, cx: &App) -> Vec<String> {
        self.state
            .read(cx)
            .snapshot()
            .schema
            .iter()
            .map(|column| column.name.clone())
            .collect()
    }

    pub(crate) fn open_filter_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let columns = self.schema_columns(cx);
        let active = self.state.read(cx).selected_column().map(str::to_string);
        filter_dialog::open(window, cx, self.state.downgrade(), columns, active);
    }

    pub(crate) fn open_group_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let columns = self.schema_columns(cx);
        let active = self.state.read(cx).selected_column().map(str::to_string);
        group_dialog::open(window, cx, self.state.downgrade(), columns, active);
    }

    pub(crate) fn open_rename_dialog(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        rename_cast::open_rename(window, cx, self.state.downgrade(), column);
    }

    pub(crate) fn open_cast_dialog(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dtype = self
            .state
            .read(cx)
            .snapshot()
            .schema
            .iter()
            .find(|info| info.name == column)
            .map(|info| info.dtype.clone())
            .unwrap_or_default();
        rename_cast::open_cast(window, cx, self.state.downgrade(), column, dtype);
    }

    pub(crate) fn open_fill_dialog(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        rename_cast::open_fill(window, cx, self.state.downgrade(), column);
    }

    fn on_open_file(&mut self, _: &OpenFile, _: &mut Window, cx: &mut Context<Self>) {
        self.open_file(cx);
    }

    fn on_undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        self.undo(window, cx);
    }

    fn on_redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        self.redo(window, cx);
    }

    fn toolbar(&self, snapshot: &WorkspaceSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = snapshot.has_file() && !snapshot.loading;

        h_flex()
            .id("toolbar")
            .w_full()
            .h(px(46.))
            .px_3()
            .gap_2()
            .items_center()
            .flex_none()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("toolbar-open")
                    .small()
                    .primary()
                    .label("Open File")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_file(cx))),
            )
            .child(divider(cx))
            .child(
                Button::new("toolbar-undo")
                    .small()
                    .ghost()
                    .label("Undo")
                    .disabled(!snapshot.can_undo)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.undo(window, cx)),
                    ),
            )
            .child(
                Button::new("toolbar-redo")
                    .small()
                    .ghost()
                    .label("Redo")
                    .disabled(!snapshot.can_redo)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.redo(window, cx)),
                    ),
            )
            .child(divider(cx))
            .child(
                Button::new("toolbar-filter")
                    .small()
                    .ghost()
                    .label("+ Filter")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_filter_dialog(window, cx)
                    })),
            )
            .child(
                Button::new("toolbar-group-by")
                    .small()
                    .ghost()
                    .label("Group By")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_group_dialog(window, cx)
                    })),
            )
            .child(
                Button::new("toolbar-deduplicate")
                    .small()
                    .ghost()
                    .label("Deduplicate")
                    .disabled(!ready)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.deduplicate(window, cx)
                        }),
                    ),
            )
            .child(divider(cx))
            .child(
                Button::new("toolbar-export")
                    .small()
                    .ghost()
                    .label(if snapshot.exporting {
                        "Exporting…"
                    } else {
                        "Export Data"
                    })
                    .disabled(!snapshot.can_export())
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.export_data(window, cx)
                        }),
                    ),
            )
            .child(
                Button::new("toolbar-copy-python")
                    .small()
                    .ghost()
                    .label("Copy Python Code")
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.copy_python_code(window, cx)
                    })),
            )
            .child(div().flex_1())
            .when(snapshot.loading, |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Opening…"),
                )
            })
    }

    fn body(&self, snapshot: &WorkspaceSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex_1().w_full().min_h_0().child(
            h_resizable("workspace-panes")
                .child(
                    resizable_panel()
                        .size(px(270.))
                        .flex_none()
                        .child(pipeline_panel::render(snapshot, cx)),
                )
                .child(resizable_panel().child(self.data_pane(snapshot, cx)))
                .child(
                    resizable_panel()
                        .size(px(300.))
                        .flex_none()
                        .child(inspector_panel::render(snapshot, cx)),
                ),
        )
    }

    fn data_pane(&self, snapshot: &WorkspaceSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("data-pane")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .child(self.data_header(snapshot, cx))
            .child(self.data_body(snapshot, cx))
    }

    fn data_header(
        &self,
        snapshot: &WorkspaceSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id("data-header")
            .w_full()
            .h(px(40.))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        snapshot
                            .file_name
                            .clone()
                            .unwrap_or_else(|| "No dataset open".to_string()),
                    ),
            )
            .when_some(snapshot.format_label, |row, label| {
                row.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(cx.theme().muted)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(label),
                )
            })
    }

    fn data_body(&self, snapshot: &WorkspaceSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div().flex_1().w_full().min_h_0();

        if snapshot.loading {
            return body.child(loading_state(snapshot, cx));
        }
        if let Some(error) = &snapshot.error
            && !snapshot.has_file()
        {
            return body.child(error_state(error.clone(), cx));
        }
        if !snapshot.has_file() {
            return body.child(empty_state(cx));
        }
        body.child(self.grid())
    }

    fn grid(&self) -> impl IntoElement {
        div().id("data-grid").size_full().min_w_0().min_h_0().child(
            DataTable::new(&self.table)
                .stripe(true)
                .scrollbar_visible(true, true),
        )
    }

    fn status_bar(&self, snapshot: &WorkspaceSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let (page_ms, page_error) = {
            let table = self.table.read(cx);
            let delegate = table.delegate();
            (
                delegate.last_page_ms(),
                delegate.page_error().map(str::to_string),
            )
        };

        h_flex()
            .id("status-bar")
            .w_full()
            .h(px(28.))
            .flex_none()
            .px_3()
            .gap_4()
            .items_center()
            .bg(cx.theme().status_bar)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .border_t_1()
            .border_color(cx.theme().status_bar_border)
            .child(
                div().max_w(px(360.)).truncate().child(
                    snapshot
                        .file_name
                        .clone()
                        .unwrap_or_else(|| "No file open".into()),
                ),
            )
            .child(div().child(format!("Rows {}", snapshot.row_count_label())))
            .child(div().child(format!(
                "{} column{}",
                snapshot.column_count(),
                if snapshot.column_count() == 1 {
                    ""
                } else {
                    "s"
                }
            )))
            .child(div().child(format!(
                "{} step{}",
                snapshot.applied_step_count(),
                if snapshot.applied_step_count() == 1 {
                    ""
                } else {
                    "s"
                }
            )))
            .when_some(page_ms, |row, milliseconds| {
                row.child(div().child(format!("Page {milliseconds} ms")))
            })
            .when(snapshot.exporting, |row| {
                row.child(div().child("Exporting…"))
            })
            .child(div().flex_1())
            .when_some(page_error, |row, error| {
                row.child(
                    div()
                        .max_w(px(360.))
                        .truncate()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .when_some(snapshot.error.clone(), |row, error| {
                row.child(
                    div()
                        .max_w(px(520.))
                        .truncate()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(div().child(snapshot.last_query_label()))
    }
}

impl Render for AppWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.state.read(cx).snapshot().clone();

        v_flex()
            .id("workspace-root")
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_open_file))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_redo))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .child(self.toolbar(&snapshot, cx))
            .child(self.body(&snapshot, cx))
            .child(self.status_bar(&snapshot, cx))
    }
}

fn divider(cx: &App) -> impl IntoElement {
    div().flex_none().w(px(1.)).h(px(18.)).bg(cx.theme().border)
}

fn empty_state(cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_8()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Open a data file"),
        )
        .child(
            div()
                .text_sm()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child("CSV, TSV and Parquet files open locally on this machine."),
        )
        .child(
            Button::new("empty-open")
                .small()
                .label("Open File")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_file(cx))),
        )
}

fn loading_state(snapshot: &WorkspaceSnapshot, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    let label = match &snapshot.file_name {
        Some(name) => format!("Opening {name}…"),
        None => "Opening file…".to_string(),
    };

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .px_8()
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Reading the schema in the background."),
        )
}

fn error_state(message: String, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    v_flex()
        .id("load-error")
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .px_8()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().danger)
                .child("The file could not be opened"),
        )
        .child(
            div()
                .max_w(px(520.))
                .text_xs()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(message),
        )
        .child(
            Button::new("retry-open")
                .small()
                .label("Open File")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_file(cx))),
        )
}

#[cfg(test)]
mod tests {
    // A glob import of the parent would also import GPUI's `test` macro and
    // shadow the built-in attribute.
    use super::WorkspaceSnapshot;

    #[test]
    fn toolbar_actions_are_disabled_without_a_file() {
        let snapshot = WorkspaceSnapshot::default();
        assert!(!(snapshot.has_file() && !snapshot.loading));
    }

    #[test]
    fn toolbar_actions_are_enabled_for_a_loaded_file() {
        let snapshot = WorkspaceSnapshot {
            file_name: Some("people.csv".to_string()),
            ..WorkspaceSnapshot::default()
        };
        assert!(snapshot.has_file() && !snapshot.loading);
    }

    #[test]
    fn toolbar_actions_stay_disabled_while_loading() {
        let snapshot = WorkspaceSnapshot {
            file_name: Some("people.csv".to_string()),
            loading: true,
            ..WorkspaceSnapshot::default()
        };
        assert!(!(snapshot.has_file() && !snapshot.loading));
    }
}
