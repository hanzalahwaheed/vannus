//! Paged Polars data grid.
//!
//! [`PolarsTableDelegate`] pages the active lazy result through
//! [`PageCache`]. Cells are formatted from the cached page on demand, so a
//! frame is never converted to an owned grid of strings. Missing pages are
//! collected on the background executor and inserted on the foreground.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use polars::prelude::{AnyValue, DataFrame, IdxSize, LazyFrame, PolarsResult};

use crate::engine::{ColumnInfo, PAGE_SIZE, PageCache, TransformStep};
use crate::state::WorkspaceState;
use crate::ui::workspace::AppWorkspace;

/// Rows requested on every dataset reset until the exact count arrives.
pub const INITIAL_ROW_COUNT: usize = PAGE_SIZE;

/// Delegate that pages a lazy Polars frame on demand.
pub struct PolarsTableDelegate {
    cache: PageCache,
    frame: Option<LazyFrame>,
    schema: Vec<ColumnInfo>,
    row_count: usize,
    generation: u64,
    failed_pages: HashSet<usize>,
    last_page_ms: Option<u64>,
    page_error: Option<String>,
    /// Column whose header shows the current sort direction.
    sort_column: Option<String>,
    /// Direction shown in the sorted column header.
    sort_order: ColumnSort,
    /// History owner for sort and header commands.
    state: WeakEntity<WorkspaceState>,
    /// Dialog owner for header commands.
    workspace: WeakEntity<AppWorkspace>,
}

impl Default for PolarsTableDelegate {
    fn default() -> Self {
        Self::new(WeakEntity::new_invalid(), WeakEntity::new_invalid())
    }
}

impl PolarsTableDelegate {
    /// Create an empty delegate with no dataset.
    pub fn new(state: WeakEntity<WorkspaceState>, workspace: WeakEntity<AppWorkspace>) -> Self {
        Self {
            cache: PageCache::with_default_capacity(),
            frame: None,
            schema: Vec::new(),
            row_count: 0,
            generation: 0,
            failed_pages: HashSet::new(),
            last_page_ms: None,
            page_error: None,
            sort_column: None,
            sort_order: ColumnSort::Default,
            state,
            workspace,
        }
    }

    /// Install a new dataset, discard every cached page and load page 0.
    ///
    /// The caller refreshes the table after this call. Row count starts at one
    /// estimated page so that page 0 can be requested without a count query.
    pub fn reset(
        &mut self,
        frame: Option<LazyFrame>,
        schema: Vec<ColumnInfo>,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.generation = self.generation.wrapping_add(1);
        self.cache.clear_all();
        self.failed_pages.clear();
        self.frame = frame;
        self.schema = schema;
        self.row_count = initial_row_count(self.frame.is_some());
        self.last_page_ms = None;
        self.page_error = None;
        if self
            .sort_column
            .as_deref()
            .is_some_and(|name| !self.schema.iter().any(|info| info.name == name))
        {
            self.sort_column = None;
            self.sort_order = ColumnSort::Default;
        }
        self.request_page(0, cx);
    }

    /// Apply an exact row count without touching cached pages.
    pub fn apply_exact_row_count(&mut self, exact: Option<usize>) {
        if let Some(count) = exact {
            self.row_count = count;
        }
    }

    /// Current local row count.
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// Generation of the active dataset.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Duration of the last completed page query, in milliseconds.
    pub fn last_page_ms(&self) -> Option<u64> {
        self.last_page_ms
    }

    /// Latest page read error, if any.
    pub fn page_error(&self) -> Option<&str> {
        self.page_error.as_deref()
    }

    /// Start a background read for `page_id` when it is not cached or in
    /// flight and stays inside the current row count.
    fn request_page(&mut self, page_id: usize, cx: &mut Context<TableState<Self>>) {
        if page_id > last_page_index(self.row_count) || self.failed_pages.contains(&page_id) {
            return;
        }
        let Some(frame) = self.frame.clone() else {
            return;
        };
        if !self.cache.begin_load(page_id) {
            return;
        }

        let generation = self.generation;
        cx.spawn(async move |table, cx| {
            let started = Instant::now();
            let result = cx
                .background_spawn(async move {
                    frame
                        .slice((page_id * PAGE_SIZE) as i64, PAGE_SIZE as IdxSize)
                        .collect()
                })
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;

            let _ = table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .finish_page(generation, page_id, result, elapsed_ms, cx);
            });
        })
        .detach();
    }

    /// Insert a finished page on the foreground, unless its dataset is stale.
    fn finish_page(
        &mut self,
        generation: u64,
        page_id: usize,
        result: PolarsResult<DataFrame>,
        elapsed_ms: u64,
        cx: &mut Context<TableState<Self>>,
    ) {
        if generation != self.generation {
            return;
        }

        match result {
            Ok(frame) => {
                self.cache.finish_load(page_id, Arc::new(frame));
                self.page_error = None;
            }
            Err(error) => {
                self.cache.cancel_load(page_id);
                self.failed_pages.insert(page_id);
                self.page_error = Some(format!("Could not read page {}: {error}", page_id + 1));
            }
        }

        self.last_page_ms = Some(elapsed_ms);
        cx.notify();
    }

    fn request_visible_pages(
        &mut self,
        visible_range: Range<usize>,
        cx: &mut Context<TableState<Self>>,
    ) {
        if visible_range.is_empty() || self.frame.is_none() {
            return;
        }

        let last_page = last_page_index(self.row_count);
        let first = page_of_row(visible_range.start);
        let last = page_of_row(visible_range.end.saturating_sub(1)).min(last_page);
        for page in first..=last {
            if !self.cache.contains(page) {
                self.request_page(page, cx);
            }
        }

        let next = last.saturating_add(1);
        if next <= last_page && !self.cache.contains(next) {
            self.request_page(next, cx);
        }
    }

    /// Text for a cached cell, or `None` when its page is not cached.
    fn peek_cell(&self, row_ix: usize, col_ix: usize) -> Option<String> {
        let page = self.cache.peek(page_of_row(row_ix))?;
        Some(cell_text(page, row_in_page(row_ix), col_ix))
    }
}

impl TableDelegate for PolarsTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.schema.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.row_count
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let Some(info) = self.schema.get(col_ix) else {
            return Column::new("", "").width(px(140.));
        };
        Column::new(info.name.clone(), info.name.clone())
            .width(px(column_width(&info.name, &info.dtype)))
            .sort(column_sort(
                self.sort_column.as_deref(),
                self.sort_order,
                &info.name,
            ))
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(info) = self.schema.get(col_ix) else {
            return div().into_any_element();
        };

        let column = info.name.clone();
        let menu = header_context_menu(column.clone(), self.workspace.clone());

        h_flex()
            .id(("grid-header", col_ix))
            .w_full()
            .min_w_0()
            .gap_1p5()
            .items_center()
            .context_menu(menu)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(column),
            )
            .child(
                div()
                    .flex_none()
                    .px_1()
                    .py_0p5()
                    .rounded_sm()
                    .bg(cx.theme().muted)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(info.dtype.clone()),
            )
            .into_any_element()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let descending = match sort {
            ColumnSort::Ascending => false,
            ColumnSort::Descending => true,
            ColumnSort::Default => {
                self.sort_column = None;
                self.sort_order = ColumnSort::Default;
                return;
            }
        };
        let Some(info) = self.schema.get(col_ix) else {
            return;
        };
        self.sort_column = Some(info.name.clone());
        self.sort_order = sort;
        let step = TransformStep::sort(info.name.clone(), descending);
        // The table is locked for this call. The state method only mutates the
        // engine and defers its notification, so the grid reset runs later.
        let _ = self
            .state
            .update(cx, |state, cx| state.add_step(step, window, cx));
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let page_id = page_of_row(row_ix);
        if let Some(page) = self.cache.get(page_id) {
            return div()
                .w_full()
                .min_w_0()
                .truncate()
                .child(cell_text(&page, row_in_page(row_ix), col_ix))
                .into_any_element();
        }

        self.request_page(page_id, cx);
        div()
            .w_full()
            .text_color(cx.theme().muted_foreground.opacity(0.5))
            .child("…")
            .into_any_element()
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        self.peek_cell(row_ix, col_ix).map(SharedString::from)
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.peek_cell(row_ix, col_ix).unwrap_or_default()
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .child(div().text_sm().child("No rows to show"))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("The active pipeline returned no rows."),
            )
            .into_any_element()
    }

    fn visible_rows_changed(
        &mut self,
        visible_range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.request_visible_pages(visible_range, cx);
    }
}

/// Build the right-click menu for one column header.
///
/// All commands act through the workspace entity, so dialogs stay owned by
/// [`AppWorkspace`] and survive dialog layer rebuilds.
fn header_context_menu(
    column: String,
    workspace: WeakEntity<AppWorkspace>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let drop = menu_item("Drop Column", &workspace, {
            let column = column.clone();
            move |workspace, window, cx| workspace.drop_column(column.clone(), window, cx)
        });
        let rename = menu_item("Rename Column…", &workspace, {
            let column = column.clone();
            move |workspace, window, cx| {
                workspace.open_rename_dialog(column.clone(), window, cx);
            }
        });
        let cast = menu_item("Cast Type…", &workspace, {
            let column = column.clone();
            move |workspace, window, cx| workspace.open_cast_dialog(column.clone(), window, cx)
        });
        let fill = menu_item("Fill Nulls…", &workspace, {
            let column = column.clone();
            move |workspace, window, cx| workspace.open_fill_dialog(column.clone(), window, cx)
        });
        let inspect = menu_item("Inspect Column", &workspace, {
            let column = column.clone();
            move |workspace, _, cx| workspace.inspect_column(column.clone(), cx)
        });

        menu.item(drop)
            .item(rename)
            .item(cast)
            .item(fill)
            .separator()
            .item(inspect)
    }
}

/// One menu item that calls a workspace method.
fn menu_item(
    label: &'static str,
    workspace: &WeakEntity<AppWorkspace>,
    handler: impl Fn(&mut AppWorkspace, &mut Window, &mut Context<AppWorkspace>) + 'static,
) -> PopupMenuItem {
    let workspace = workspace.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = workspace.update(cx, |workspace, cx| {
            handler(workspace, window, cx);
        });
    })
}

/// Page that holds `row_ix`.
fn page_of_row(row_ix: usize) -> usize {
    row_ix / PAGE_SIZE
}

/// Row position inside its page.
fn row_in_page(row_ix: usize) -> usize {
    row_ix % PAGE_SIZE
}

/// Last page index that can hold a row for `row_count` rows.
fn last_page_index(row_count: usize) -> usize {
    row_count.saturating_sub(1) / PAGE_SIZE
}

/// Row count used immediately after a dataset reset.
fn initial_row_count(has_frame: bool) -> usize {
    if has_frame { INITIAL_ROW_COUNT } else { 0 }
}

/// Sort indicator for one column header.
fn column_sort(current: Option<&str>, order: ColumnSort, name: &str) -> ColumnSort {
    if current == Some(name) {
        order
    } else {
        ColumnSort::Default
    }
}

/// Width in pixels for a column header, based on its name and dtype badge.
fn column_width(name: &str, dtype: &str) -> f32 {
    let name_width = name.chars().count() as f32 * 8.0 + 56.0;
    let dtype_width = dtype.chars().count() as f32 * 6.0 + 56.0;
    name_width.max(dtype_width).clamp(110., 280.)
}

/// Text for one cell. A null value renders as empty text.
fn cell_text(frame: &DataFrame, local_row: usize, col_ix: usize) -> String {
    let Some(column) = frame.columns().get(col_ix) else {
        return String::new();
    };
    match column.get(local_row) {
        Ok(value) => format_any_value(value),
        Err(_) => String::new(),
    }
}

/// Format a Polars value on demand.
fn format_any_value(value: AnyValue<'_>) -> String {
    match value {
        AnyValue::Null => String::new(),
        AnyValue::String(value) => value.to_string(),
        AnyValue::StringOwned(value) => value.to_string(),
        value => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    // A glob import of the parent would also import GPUI's `test` macro and
    // shadow the built-in attribute.
    use super::{
        AnyValue, PAGE_SIZE, cell_text, column_sort, column_width, format_any_value,
        initial_row_count, last_page_index, page_of_row, row_in_page,
    };
    use gpui_kit::component::table::ColumnSort;

    #[test]
    fn page_coordinates_split_rows_into_pages() {
        assert_eq!(page_of_row(0), 0);
        assert_eq!(page_of_row(PAGE_SIZE - 1), 0);
        assert_eq!(page_of_row(PAGE_SIZE), 1);
        assert_eq!(page_of_row(PAGE_SIZE * 2 + 3), 2);

        assert_eq!(row_in_page(0), 0);
        assert_eq!(row_in_page(PAGE_SIZE - 1), PAGE_SIZE - 1);
        assert_eq!(row_in_page(PAGE_SIZE), 0);
        assert_eq!(row_in_page(PAGE_SIZE * 2 + 3), 3);
    }

    #[test]
    fn last_page_index_covers_empty_and_partial_pages() {
        assert_eq!(last_page_index(0), 0);
        assert_eq!(last_page_index(1), 0);
        assert_eq!(last_page_index(PAGE_SIZE), 0);
        assert_eq!(last_page_index(PAGE_SIZE + 1), 1);
    }

    #[test]
    fn resets_estimate_one_page_only_with_a_frame() {
        assert_eq!(initial_row_count(true), PAGE_SIZE);
        assert_eq!(initial_row_count(false), 0);
    }

    #[test]
    fn only_the_sorted_column_shows_a_sort_indicator() {
        assert_eq!(
            column_sort(Some("score"), ColumnSort::Descending, "score"),
            ColumnSort::Descending
        );
        assert_eq!(
            column_sort(Some("score"), ColumnSort::Ascending, "score"),
            ColumnSort::Ascending
        );
        assert_eq!(
            column_sort(Some("score"), ColumnSort::Descending, "name"),
            ColumnSort::Default
        );
        assert_eq!(
            column_sort(None, ColumnSort::Ascending, "score"),
            ColumnSort::Default
        );
    }

    #[test]
    fn column_widths_stay_inside_bounds() {
        assert_eq!(column_width("", ""), 110.);
        assert_eq!(column_width(&"x".repeat(400), "str"), 280.);
        assert!(column_width("longer_name", "str") > column_width("id", "i8"));
    }

    #[test]
    fn null_values_render_as_empty_text() {
        assert_eq!(format_any_value(AnyValue::Null), "");
        assert_eq!(format_any_value(AnyValue::Int64(42)), "42");
        assert_eq!(format_any_value(AnyValue::Boolean(true)), "true");
        assert_eq!(format_any_value(AnyValue::String("hello")), "hello");
    }

    #[test]
    fn cell_text_reads_columns_by_index() {
        use polars::prelude::*;

        let frame = df!("name" => &["Alice", "Bob"], "score" => &[Some(10i64), None]).unwrap();
        assert_eq!(cell_text(&frame, 0, 0), "Alice");
        assert_eq!(cell_text(&frame, 1, 1), "");
        assert_eq!(cell_text(&frame, 9, 0), "");
        assert_eq!(cell_text(&frame, 0, 9), "");
    }
}
