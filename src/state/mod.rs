//! Application state shared by the workspace UI.
//!
//! [`WorkspaceState`] coordinates the headless [`DatasetEngine`] with the work
//! the UI cannot do on its own: showing a file picker, scanning a source in
//! the background, and resolving the exact row count.
//!
//! Every background result carries the revision it was started for. A result
//! from an older file or an older history change is discarded, so slow work
//! can never overwrite newer state.

pub mod history;

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::{AppContext as _, ClipboardItem, Context, Task, Window};
use rfd::AsyncFileDialog;

use crate::engine::{
    ColumnInfo, ColumnProfile, DatasetEngine, FillStrategy, FilterOp, PAGE_SIZE, TransformStep,
    profile_column,
};

/// Output format for one export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Comma-separated values.
    Csv,
    /// Apache Parquet.
    Parquet,
}

/// User-visible result of one background export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportNotice {
    /// The file was written.
    Success(String),
    /// The export did not write a usable file.
    Error(String),
}

/// Resolve the save path and format for an export.
///
/// A path without an extension gets `.csv`. Any extension other than `.csv`,
/// `.parquet` or `.pq` is rejected.
pub fn resolve_export_path(path: impl Into<PathBuf>) -> Result<(PathBuf, ExportFormat), String> {
    let path = path.into();
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "" => Ok((path.with_extension("csv"), ExportFormat::Csv)),
        "csv" => Ok((path, ExportFormat::Csv)),
        "parquet" | "pq" => Ok((path, ExportFormat::Parquet)),
        other => Err(format!(
            "Unsupported export format “.{other}”. Choose .csv or .parquet."
        )),
    }
}

/// File name suggested by the export dialog.
pub fn default_export_file_name(file_name: Option<&str>) -> String {
    match file_name {
        Some(name) if !name.is_empty() => {
            let stem = std::path::Path::new(name)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.to_string());
            format!("{stem}.csv")
        }
        _ => "export.csv".to_string(),
    }
}

/// Identity of one background profile request.
///
/// A result is accepted only when both fields still match the workspace. The
/// revision catches file and history changes; the id catches a different
/// column selection within the same revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProfileRequest {
    revision: u64,
    id: u64,
}

impl ProfileRequest {
    /// Return `true` when this request is still the active one.
    fn is_current(self, revision: u64, id: u64) -> bool {
        self.revision == revision && self.id == id
    }
}

/// One applied transform, rendered as a short line in the pipeline panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepSummary {
    /// Concise description of the transform.
    pub summary: String,
    /// Disabled steps stay in the list but do not affect the data.
    pub enabled: bool,
}

/// An immutable view of [`WorkspaceState`] for rendering.
///
/// Render code reads this snapshot instead of the engine, so the UI never
/// touches a query or runs it while drawing.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceSnapshot {
    /// Base name of the open file, or the file that is loading.
    pub file_name: Option<String>,
    /// Human-readable source format, for example `CSV` or `Parquet`.
    pub format_label: Option<&'static str>,
    /// Active columns in schema order.
    pub schema: Vec<ColumnInfo>,
    /// Applied transforms in application order.
    pub steps: Vec<StepSummary>,
    /// Resolved row count. `None` while the background count is running.
    pub exact_row_count: Option<usize>,
    /// Cheap estimate used until the exact count arrives.
    pub estimated_row_count: Option<usize>,
    /// Duration of the last background query, in milliseconds.
    pub last_query_ms: Option<u64>,
    /// Whether the engine can undo a step.
    pub can_undo: bool,
    /// Whether the engine can redo a step.
    pub can_redo: bool,
    /// Whether a file is being opened.
    pub loading: bool,
    /// Latest user-visible error.
    pub error: Option<String>,
    /// Column chosen in the inspector.
    pub selected_column: Option<String>,
    /// Profile of the selected column, when a background query has finished.
    pub profile: Option<ColumnProfile>,
    /// Whether a background profile query is running.
    pub profile_loading: bool,
    /// Latest profile query error.
    pub profile_error: Option<String>,
    /// Whether a background export is running.
    pub exporting: bool,
}

impl WorkspaceSnapshot {
    /// Number of active columns.
    pub fn column_count(&self) -> usize {
        self.schema.len()
    }

    /// Schema entry for the selected column, when it still exists.
    pub fn selected_column_info(&self) -> Option<&ColumnInfo> {
        let selected = self.selected_column.as_deref()?;
        self.schema.iter().find(|info| info.name == selected)
    }

    /// Whether the toolbar can start an export.
    pub fn can_export(&self) -> bool {
        self.has_file() && !self.loading && !self.exporting
    }

    /// Number of applied transforms.
    pub fn applied_step_count(&self) -> usize {
        self.steps.len()
    }

    /// Whether there is a dataset to show.
    pub fn has_file(&self) -> bool {
        self.file_name.is_some()
    }

    /// Row count for the status bar: an exact number, a marked estimate, or a
    /// loading marker.
    pub fn row_count_label(&self) -> String {
        if let Some(count) = self.exact_row_count {
            format_count(count)
        } else if let Some(count) = self.estimated_row_count {
            format!("~{} (estimating…)", format_count(count))
        } else if self.loading {
            "Reading…".to_string()
        } else {
            "—".to_string()
        }
    }

    /// Formatted duration of the last background query.
    pub fn last_query_label(&self) -> String {
        match self.last_query_ms {
            Some(milliseconds) => format!("Last query {milliseconds} ms"),
            None => "Last query —".to_string(),
        }
    }
}

/// Inputs the data grid needs to page through the active result.
///
/// The query is the SQL text of the engine plan. Building this
/// snapshot never runs a query.
#[derive(Clone, Default)]
pub struct GridSnapshot {
    /// Monotonic revision of the active dataset.
    pub revision: u64,
    /// Active lazy plan, or `None` when no dataset is open.
    pub frame: Option<String>,
    /// Active columns in schema order.
    pub schema: Vec<ColumnInfo>,
    /// Resolved row count, when the background count has finished.
    pub exact_row_count: Option<usize>,
    /// Cheap estimate used until the exact count arrives.
    pub estimated_row_count: Option<usize>,
    /// Whether a dataset is installed.
    pub has_file: bool,
}

/// Coordinates the dataset engine and asynchronous UI work.
pub struct WorkspaceState {
    engine: Option<DatasetEngine>,
    revision: u64,
    loading: bool,
    loading_name: Option<String>,
    error: Option<String>,
    estimated_row_count: Option<usize>,
    exact_row_count: Option<usize>,
    last_query_ms: Option<u64>,
    selected_column: Option<String>,
    profile: Option<ColumnProfile>,
    profile_loading: bool,
    profile_error: Option<String>,
    profile_request_id: u64,
    exporting: bool,
    export_generation: u64,
    snapshot: WorkspaceSnapshot,
    load_task: Option<Task<()>>,
    count_task: Option<Task<()>>,
    profile_task: Option<Task<()>>,
    export_task: Option<Task<()>>,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        let mut state = Self {
            engine: None,
            revision: 0,
            loading: false,
            loading_name: None,
            error: None,
            estimated_row_count: None,
            exact_row_count: None,
            last_query_ms: None,
            selected_column: None,
            profile: None,
            profile_loading: false,
            profile_error: None,
            profile_request_id: 0,
            exporting: false,
            export_generation: 0,
            snapshot: WorkspaceSnapshot::default(),
            load_task: None,
            count_task: None,
            profile_task: None,
            export_task: None,
        };
        state.refresh_snapshot();
        state
    }
}

impl WorkspaceState {
    /// Create an empty workspace.
    pub fn new() -> Self {
        Self::default()
    }

    /// The current render snapshot.
    pub fn snapshot(&self) -> &WorkspaceSnapshot {
        &self.snapshot
    }

    /// Monotonic revision of the open file and its applied history.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Grid inputs: the active lazy plan, schema and row counts.
    ///
    /// Cloning the lazy plan is a shallow copy. This never runs a query and
    /// never resolves the exact row count.
    pub fn grid_snapshot(&self) -> GridSnapshot {
        GridSnapshot {
            revision: self.revision,
            frame: self
                .engine
                .as_ref()
                .and_then(|engine| engine.active_query().ok()),
            schema: self.snapshot.schema.clone(),
            exact_row_count: self.exact_row_count,
            estimated_row_count: self.estimated_row_count,
            has_file: self.snapshot.has_file(),
        }
    }

    /// Latest user-visible error.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether a file is being opened.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Column chosen in the inspector, if any.
    pub fn selected_column(&self) -> Option<&str> {
        self.selected_column.as_deref()
    }

    /// Choose the column the inspector describes.
    ///
    /// A new selection starts a background profile for that column. Selecting
    /// another column cancels the profile already in flight.
    pub fn select_column(&mut self, column: Option<String>, cx: &mut Context<Self>) {
        let column = column.filter(|name| {
            self.engine
                .as_ref()
                .is_some_and(|engine| engine.column(name).is_some())
        });
        if self.selected_column == column {
            return;
        }

        self.selected_column = column;
        self.cancel_profile();
        self.refresh_snapshot();
        if self.selected_column.is_some() {
            self.start_profile(cx);
        }
        cx.notify();
    }

    /// Start a background profile for the selected column.
    ///
    /// The query runs on a cloned lazy plan, so it never collects the full
    /// dataset and never moves the engine away from the UI.
    fn start_profile(&mut self, cx: &mut Context<Self>) {
        let Some(column) = self.selected_column.clone() else {
            return;
        };
        let dtype = self
            .engine
            .as_ref()
            .and_then(|engine| engine.column(&column))
            .map(|info| info.dtype.clone())
            .unwrap_or_default();
        let frame = match self.engine.as_ref().map(DatasetEngine::active_query) {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => {
                self.profile_error = Some(format!("Could not build the profile query: {error:#}"));
                self.profile_loading = false;
                self.refresh_snapshot();
                return;
            }
            None => return,
        };

        self.profile_request_id = self.profile_request_id.wrapping_add(1);
        let request = ProfileRequest {
            revision: self.revision,
            id: self.profile_request_id,
        };
        self.profile = None;
        self.profile_loading = true;
        self.profile_error = None;
        self.refresh_snapshot();

        let task = cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let result = cx
                .background_spawn(async move { profile_column(&frame, &column, &dtype) })
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;

            let _ = this.update(cx, |state, cx| {
                state.finish_profile(request, result, elapsed_ms, cx);
            });
        });

        self.profile_task = Some(task);
    }

    /// Apply a background profile only when it is still the active request.
    fn finish_profile(
        &mut self,
        request: ProfileRequest,
        result: crate::engine::EngineResult<ColumnProfile>,
        elapsed_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if !request.is_current(self.revision, self.profile_request_id) {
            return;
        }

        self.profile_loading = false;
        self.last_query_ms = Some(elapsed_ms);
        match result {
            Ok(profile) => {
                self.profile = Some(profile);
                self.profile_error = None;
            }
            Err(error) => {
                self.profile = None;
                self.profile_error = Some(format!("Could not profile the column: {error:#}"));
            }
        }
        self.refresh_snapshot();
        cx.notify();
    }

    /// Drop the current profile and invalidate any result still in flight.
    fn cancel_profile(&mut self) {
        self.profile_request_id = self.profile_request_id.wrapping_add(1);
        self.profile_task = None;
        self.profile = None;
        self.profile_loading = false;
        self.profile_error = None;
    }

    /// Drop an export and invalidate any result still in flight.
    fn cancel_export(&mut self) {
        self.export_generation = self.export_generation.wrapping_add(1);
        self.export_task = None;
        self.exporting = false;
    }

    /// Copy DuckDB SQL and Python DuckDB scripts for the enabled steps.
    pub fn copy_python_code(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(engine) = self.engine.as_ref() else {
            return self.fail("Open a data file before copying Python code.", window, cx);
        };
        let code = match engine.to_scripts() {
            Ok(code) => code,
            Err(error) => {
                return self.fail(
                    &format!("Could not build the scripts: {error:#}"),
                    window,
                    cx,
                );
            }
        };
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        window.push_notification(
            Notification::success("DuckDB SQL and Python code copied to the clipboard."),
            cx,
        );
        true
    }

    /// Ask for a save path, then export the active result in the background.
    ///
    /// The engine is cloned before the background work starts, so the UI keeps
    /// its own engine and stays responsive while the file is written.
    pub fn export_active(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.exporting {
            return;
        }
        if self.engine.is_none() {
            self.fail("Open a data file before exporting.", window, cx);
            return;
        }

        self.export_generation = self.export_generation.wrapping_add(1);
        let generation = self.export_generation;
        let revision = self.revision;
        let suggested_name = default_export_file_name(self.snapshot.file_name.as_deref());
        self.exporting = true;
        self.refresh_snapshot();
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let chosen = AsyncFileDialog::new()
                .set_title("Export data")
                .add_filter("CSV", &["csv"])
                .add_filter("Parquet", &["parquet", "pq"])
                .set_file_name(&suggested_name)
                .save_file()
                .await;

            let Some(handle) = chosen else {
                let _ = this.update(cx, |state, cx| {
                    state.finish_export_cancelled(generation, cx);
                });
                return;
            };

            let (path, format) = match resolve_export_path(handle.path().to_path_buf()) {
                Ok(selection) => selection,
                Err(message) => {
                    let notice = this
                        .update(cx, |state, cx| {
                            state.finish_export_error(generation, message, cx)
                        })
                        .ok()
                        .flatten();
                    if let Some(notice) = notice {
                        let _ = cx.update(|window, cx| {
                            window.push_notification(Notification::error(notice), cx);
                        });
                    }
                    return;
                }
            };

            let engine = this
                .update(cx, |state, _| state.export_engine(generation, revision))
                .ok()
                .flatten();
            let Some(engine) = engine else {
                return;
            };

            let started = Instant::now();
            let result = cx
                .background_spawn(async move {
                    match format {
                        ExportFormat::Csv => engine.export_csv(&path),
                        ExportFormat::Parquet => engine.export_parquet(&path),
                    }
                })
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;

            let notice = this
                .update(cx, |state, cx| {
                    state.finish_export(revision, generation, result, elapsed_ms, cx)
                })
                .ok()
                .flatten();
            if let Some(notice) = notice {
                let _ = cx.update(|window, cx| {
                    let notification = match notice {
                        ExportNotice::Success(message) => Notification::success(message),
                        ExportNotice::Error(message) => Notification::error(message),
                    };
                    window.push_notification(notification, cx);
                });
            }
        });

        self.export_task = Some(task);
    }

    /// Clone of the engine for an export that is still current.
    fn export_engine(&self, generation: u64, revision: u64) -> Option<DatasetEngine> {
        if generation != self.export_generation || revision != self.revision {
            return None;
        }
        self.engine.clone()
    }

    /// Clear the exporting flag when the save dialog is dismissed.
    fn finish_export_cancelled(&mut self, generation: u64, cx: &mut Context<Self>) {
        if generation != self.export_generation {
            return;
        }
        self.exporting = false;
        self.refresh_snapshot();
        cx.notify();
    }

    /// Report a rejected save path and return the message for a notification.
    fn finish_export_error(
        &mut self,
        generation: u64,
        message: String,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if generation != self.export_generation {
            return None;
        }
        self.exporting = false;
        self.error = Some(message.clone());
        self.refresh_snapshot();
        cx.notify();
        Some(message)
    }

    /// Apply a finished export and return the notification to show.
    fn finish_export(
        &mut self,
        revision: u64,
        generation: u64,
        result: anyhow::Result<crate::engine::ExportReport>,
        elapsed_ms: u64,
        cx: &mut Context<Self>,
    ) -> Option<ExportNotice> {
        if generation != self.export_generation || revision != self.revision {
            return None;
        }

        self.exporting = false;
        self.last_query_ms = Some(elapsed_ms);
        let notice = match result {
            Ok(report) => {
                self.error = None;
                ExportNotice::Success(format!(
                    "Exported {} rows to {}.",
                    format_count(report.rows),
                    file_name(&report.path)
                ))
            }
            Err(error) => {
                let message = format!("Export failed: {error:#}");
                self.error = Some(message.clone());
                ExportNotice::Error(message)
            }
        };
        self.refresh_snapshot();
        cx.notify();
        Some(notice)
    }

    /// Number of applied transforms, read from the engine when present.
    pub fn applied_step_count(&self) -> usize {
        self.engine
            .as_ref()
            .map(|engine| engine.applied_steps().len())
            .unwrap_or(0)
    }

    /// Whether the engine can undo a step.
    pub fn can_undo(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.history().can_undo())
    }

    /// Whether the engine can redo a step.
    pub fn can_redo(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.history().can_redo())
    }

    /// Show the file picker, then open the chosen file in the background.
    ///
    /// The UI thread only runs the dialog and the state updates. Scanning the
    /// schema and counting rows both run on the background executor.
    pub fn open_file(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let Some(handle) = AsyncFileDialog::new()
                .set_title("Open data file")
                .add_filter("Data files", &["csv", "tsv", "parquet", "pq"])
                .add_filter("CSV", &["csv"])
                .add_filter("TSV", &["tsv"])
                .add_filter("Parquet", &["parquet", "pq"])
                .pick_file()
                .await
            else {
                return;
            };

            let path = handle.path().to_path_buf();
            let Ok(revision) = this.update(cx, |state, cx| state.begin_load(path.clone(), cx))
            else {
                return;
            };

            let open_path = path;
            let started = Instant::now();
            let opened = cx
                .background_spawn(async move { DatasetEngine::open(&open_path) })
                .await;
            let elapsed_ms = started.elapsed().as_millis() as u64;

            let _ = this.update(cx, |state, cx| {
                state.finish_open(revision, opened, elapsed_ms, cx);
            });
        });

        self.load_task = Some(task);
    }

    /// Append and apply a transform step.
    ///
    /// Returns `true` only when the engine applied the step. The revision and
    /// the background row count move only on a successful mutation. The final
    /// [`Context::notify`] is deferred, so an observer can safely reset the
    /// table after the current entity update ends.
    pub fn add_step(
        &mut self,
        step: TransformStep,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine
                .add_step(step)
                .map(|()| true)
                .map_err(|error| format!("{error:#}")),
            None => return self.fail("Open a data file before adding a step.", window, cx),
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Enable or disable one applied step.
    pub fn toggle_step(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine
                .toggle_step(index)
                .map_err(|error| format!("{error:#}")),
            None => return false,
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Remove one applied step.
    pub fn delete_step(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine
                .delete_step(index)
                .map_err(|error| format!("{error:#}")),
            None => return false,
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Move one applied step to another applied position.
    pub fn move_step(
        &mut self,
        from: usize,
        to: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine
                .move_step(from, to)
                .map_err(|error| format!("{error:#}")),
            None => return false,
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Undo the last applied transform.
    pub fn undo(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine.undo().map_err(|error| format!("{error:#}")),
            None => return false,
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Redo the next redoable transform.
    pub fn redo(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let outcome = match self.engine.as_mut() {
            Some(engine) => engine.redo().map_err(|error| format!("{error:#}")),
            None => return false,
        };
        self.finish_history_change(outcome, window, cx)
    }

    /// Mark the current file as replaced and reset derived state.
    fn begin_load(&mut self, path: PathBuf, cx: &mut Context<Self>) -> u64 {
        self.revision += 1;
        self.loading = true;
        self.loading_name = Some(file_name(&path));
        self.engine = None;
        self.error = None;
        self.exact_row_count = None;
        self.estimated_row_count = None;
        self.last_query_ms = None;
        self.selected_column = None;
        self.cancel_profile();
        self.cancel_export();
        self.count_task = None;
        self.refresh_snapshot();
        cx.notify();
        self.revision
    }

    /// Install a freshly opened engine, or surface the open error.
    fn finish_open(
        &mut self,
        revision: u64,
        opened: anyhow::Result<DatasetEngine>,
        elapsed_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if revision != self.revision {
            return;
        }

        self.loading = false;
        self.loading_name = None;

        match opened {
            Ok(engine) => {
                self.engine = Some(engine);
                self.error = None;
                self.estimated_row_count = Some(PAGE_SIZE);
                self.exact_row_count = None;
                self.last_query_ms = Some(elapsed_ms);
                self.refresh_snapshot();
                self.spawn_exact_count(revision, cx);
            }
            Err(error) => {
                self.engine = None;
                self.error = Some(format!("{error:#}"));
                self.refresh_snapshot();
            }
        }

        cx.notify();
    }

    /// Start the lazy count query for the active frame on the background
    /// executor. The plan is cloned so the engine stays available to the UI.
    fn spawn_exact_count(&mut self, revision: u64, cx: &mut Context<Self>) {
        let frame = match self.engine.as_ref().map(DatasetEngine::active_query) {
            Some(Ok(frame)) => frame,
            Some(Err(error)) => {
                self.error = Some(format!("Could not build the count query: {error:#}"));
                self.refresh_snapshot();
                return;
            }
            None => return,
        };

        let task = cx.spawn(async move |this, cx| {
            let (result, elapsed_ms) = cx
                .background_spawn(async move {
                    let started = Instant::now();
                    let result = crate::engine::count_query(&frame).map_err(anyhow::Error::from);
                    (result, started.elapsed().as_millis() as u64)
                })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.finish_count(revision, result, elapsed_ms, cx);
            });
        });

        self.count_task = Some(task);
    }

    /// Apply the background count only when it belongs to the current revision.
    fn finish_count(
        &mut self,
        revision: u64,
        result: anyhow::Result<usize>,
        elapsed_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if revision != self.revision {
            return;
        }

        self.last_query_ms = Some(elapsed_ms);
        match result {
            Ok(count) => {
                self.exact_row_count = Some(count);
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("Could not count rows: {error:#}"));
            }
        }
        self.refresh_snapshot();
        cx.notify();
    }

    /// Refresh schema, steps and history flags after a history mutation.
    ///
    /// A successful mutation bumps the revision and starts exactly one new
    /// background count for that revision. The notification is deferred so a
    /// table observer resets the grid only after the table's own update ends.
    fn finish_history_change(
        &mut self,
        outcome: Result<bool, String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match outcome {
            Ok(true) => {
                self.revision += 1;
                let revision = self.revision;
                self.error = None;
                self.estimated_row_count = self
                    .exact_row_count
                    .or(self.estimated_row_count)
                    .or(Some(PAGE_SIZE));
                self.exact_row_count = None;
                self.cancel_profile();
                self.cancel_export();
                self.refresh_snapshot();
                self.spawn_exact_count(revision, cx);
                if self.selected_column.is_some() {
                    self.start_profile(cx);
                }
                defer_notify(window, cx);
                true
            }
            Ok(false) => false,
            Err(message) => self.fail(&message, window, cx),
        }
    }

    /// Record a user-visible error and schedule a redraw.
    fn fail(&mut self, message: &str, window: &Window, cx: &mut Context<Self>) -> bool {
        self.error = Some(message.to_string());
        self.refresh_snapshot();
        defer_notify(window, cx);
        false
    }

    /// Rebuild the render snapshot from the engine and the async fields.
    fn refresh_snapshot(&mut self) {
        let mut snapshot = WorkspaceSnapshot {
            exact_row_count: self.exact_row_count,
            estimated_row_count: self.estimated_row_count,
            last_query_ms: self.last_query_ms,
            loading: self.loading,
            error: self.error.clone(),
            ..WorkspaceSnapshot::default()
        };

        if let Some(engine) = &self.engine {
            snapshot.file_name = Some(file_name(engine.path()));
            snapshot.format_label = Some(engine.format().label());
            snapshot.schema = engine.schema().to_vec();
            snapshot.steps = engine.applied_steps().iter().map(step_summary).collect();
            snapshot.can_undo = engine.history().can_undo();
            snapshot.can_redo = engine.history().can_redo();
            snapshot.selected_column = self
                .selected_column
                .clone()
                .filter(|name| engine.column(name).is_some());
        } else if self.loading {
            snapshot.file_name = self.loading_name.clone();
        }

        self.selected_column = snapshot.selected_column.clone();
        if self.selected_column.is_none() {
            self.profile = None;
            self.profile_loading = false;
            self.profile_error = None;
        }
        snapshot.profile = self
            .profile
            .clone()
            .filter(|profile| self.selected_column.as_deref() == Some(profile.column.as_str()));
        snapshot.profile_loading = self.profile_loading && snapshot.profile.is_none();
        snapshot.profile_error = self.profile_error.clone();
        snapshot.exporting = self.exporting;
        self.snapshot = snapshot;
    }
}

/// Schedule the final notification at the end of the current effect cycle.
///
/// History mutations can run from a grid sort, while the table entity is
/// still locked. Deferring the notification lets the state observer reset the
/// table only after that lock is released.
fn defer_notify(window: &Window, cx: &mut Context<WorkspaceState>) {
    cx.defer_in(window, |_, _, cx| cx.notify());
}

/// Base name of a path, falling back to the full path when there is none.
fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Group digits with commas for display.
pub(crate) fn format_count(value: usize) -> String {
    let digits = value.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}

/// Short, human-readable description of one transform step.
pub fn step_summary(step: &TransformStep) -> StepSummary {
    let enabled = step.is_enabled();
    let summary = match step {
        TransformStep::Filter { col, op, value, .. } => {
            if op.needs_value() {
                format!("Filter {col} {} {value}", filter_op_label(*op))
            } else {
                format!("Filter {col} {}", filter_op_label(*op))
            }
        }
        TransformStep::Sort {
            col, descending, ..
        } => {
            if *descending {
                format!("Sort {col} descending")
            } else {
                format!("Sort {col} ascending")
            }
        }
        TransformStep::DropColumn { col, .. } => format!("Drop {col}"),
        TransformStep::RenameColumn { from, to, .. } => format!("Rename {from} to {to}"),
        TransformStep::CastColumn { col, target, .. } => format!("Cast {col} to {target:?}"),
        TransformStep::DropDuplicates { subset, .. } => match subset {
            Some(columns) if !columns.is_empty() => {
                format!("Deduplicate on {}", columns.join(", "))
            }
            _ => "Deduplicate all columns".to_string(),
        },
        TransformStep::FillNull { col, strategy, .. } => match strategy {
            FillStrategy::Literal(value) => format!("Fill {col} with {value}"),
            FillStrategy::Forward => format!("Fill {col} forward"),
            FillStrategy::Backward => format!("Fill {col} backward"),
            FillStrategy::Mean => format!("Fill {col} with mean"),
            FillStrategy::Zero => format!("Fill {col} with 0"),
        },
        TransformStep::GroupBy { keys, aggs, .. } => {
            format!(
                "Group by {} · {} aggregate{}",
                keys.join(", "),
                aggs.len(),
                if aggs.len() == 1 { "" } else { "s" }
            )
        }
    };

    StepSummary { summary, enabled }
}

fn filter_op_label(op: FilterOp) -> &'static str {
    match op {
        FilterOp::Eq => "=",
        FilterOp::NotEq => "!=",
        FilterOp::Gt => ">",
        FilterOp::Gte => ">=",
        FilterOp::Lt => "<",
        FilterOp::Lte => "<=",
        FilterOp::Contains => "contains",
        FilterOp::IsNull => "is null",
        FilterOp::IsNotNull => "is not null",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{AggFunc, ColumnInfo, SimpleDType};

    #[test]
    fn row_counts_use_group_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(1_234_567), "1,234,567");
    }

    #[test]
    fn row_count_label_prefers_the_exact_count() {
        let snapshot = WorkspaceSnapshot {
            exact_row_count: Some(42_000),
            estimated_row_count: Some(PAGE_SIZE),
            ..WorkspaceSnapshot::default()
        };
        assert_eq!(snapshot.row_count_label(), "42,000");
    }

    #[test]
    fn row_count_label_marks_an_estimate() {
        let snapshot = WorkspaceSnapshot {
            estimated_row_count: Some(PAGE_SIZE),
            ..WorkspaceSnapshot::default()
        };
        assert_eq!(snapshot.row_count_label(), "~500 (estimating…)");
    }

    #[test]
    fn row_count_label_is_empty_without_a_file() {
        let snapshot = WorkspaceSnapshot::default();
        assert_eq!(snapshot.row_count_label(), "—");
    }

    #[test]
    fn export_paths_default_to_csv() {
        let (path, format) = resolve_export_path("/tmp/people").unwrap();
        assert_eq!(path, PathBuf::from("/tmp/people.csv"));
        assert_eq!(format, ExportFormat::Csv);
    }

    #[test]
    fn export_paths_keep_known_extensions() {
        let cases = [
            ("/tmp/people.csv", ExportFormat::Csv),
            ("/tmp/people.CSV", ExportFormat::Csv),
            ("/tmp/people.parquet", ExportFormat::Parquet),
            ("/tmp/people.pq", ExportFormat::Parquet),
        ];
        for (input, expected) in cases {
            let (path, format) = resolve_export_path(input).unwrap();
            assert_eq!(path, PathBuf::from(input));
            assert_eq!(format, expected);
        }
    }

    #[test]
    fn export_paths_reject_unknown_extensions() {
        let error = resolve_export_path("/tmp/people.txt").unwrap_err();
        assert!(error.contains("txt"));
        assert!(error.contains(".csv"));
    }

    #[test]
    fn suggested_export_names_use_the_source_stem() {
        assert_eq!(
            default_export_file_name(Some("people.csv")),
            "people.csv".to_string()
        );
        assert_eq!(
            default_export_file_name(Some("sales.parquet")),
            "sales.csv".to_string()
        );
        assert_eq!(default_export_file_name(None), "export.csv");
    }

    #[test]
    fn profile_requests_need_both_revision_and_id() {
        let request = ProfileRequest { revision: 3, id: 7 };
        assert!(request.is_current(3, 7));
        assert!(!request.is_current(4, 7));
        assert!(!request.is_current(3, 8));
    }

    #[test]
    fn selected_column_info_finds_an_existing_column() {
        let snapshot = WorkspaceSnapshot {
            selected_column: Some("score".to_string()),
            schema: vec![ColumnInfo {
                name: "score".to_string(),
                dtype: "i64".to_string(),
            }],
            ..WorkspaceSnapshot::default()
        };
        assert_eq!(
            snapshot
                .selected_column_info()
                .map(|info| info.dtype.as_str()),
            Some("i64")
        );

        let missing = WorkspaceSnapshot {
            selected_column: Some("gone".to_string()),
            ..snapshot.clone()
        };
        assert!(missing.selected_column_info().is_none());
    }

    #[test]
    fn export_requires_a_loaded_file_and_no_active_export() {
        let loaded = WorkspaceSnapshot {
            file_name: Some("people.csv".to_string()),
            ..WorkspaceSnapshot::default()
        };
        assert!(loaded.can_export());
        assert!(
            !WorkspaceSnapshot {
                exporting: true,
                ..loaded.clone()
            }
            .can_export()
        );
        assert!(
            !WorkspaceSnapshot {
                loading: true,
                ..loaded
            }
            .can_export()
        );
        assert!(!WorkspaceSnapshot::default().can_export());
    }

    #[test]
    fn step_summaries_are_concise() {
        assert_eq!(
            step_summary(&TransformStep::filter("amount", FilterOp::Gt, "10")).summary,
            "Filter amount > 10"
        );
        assert_eq!(
            step_summary(&TransformStep::sort("amount", true)).summary,
            "Sort amount descending"
        );
        assert_eq!(
            step_summary(&TransformStep::drop_duplicates(None)).summary,
            "Deduplicate all columns"
        );
        assert_eq!(
            step_summary(&TransformStep::cast_column("id", SimpleDType::Int64)).summary,
            "Cast id to Int64"
        );
        let group = TransformStep::group_by(
            vec!["region".to_string()],
            vec![("amount".to_string(), AggFunc::Sum)],
        );
        assert_eq!(
            step_summary(&group).summary,
            "Group by region · 1 aggregate"
        );
    }
}
