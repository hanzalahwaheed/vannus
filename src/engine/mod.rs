//! Headless data engine.
//!
//! Everything in this module is independent of GPUI and can run in tests or a
//! background worker.

pub mod cache;
pub mod pipeline;
pub mod profiler;
pub mod sql;

use std::fs::File;
use std::io::{BufWriter, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;
use polars::io::prelude::*;
use polars::prelude::*;
use serde::{Deserialize, Serialize};

pub use cache::{PAGE_CACHE_CAPACITY, PAGE_SIZE, PageCache};
pub use pipeline::{
    AggFunc, FillStrategy, FilterOp, Pipeline, SimpleDType, TransformStep, aggregate_output_name,
    compile_all, compile_steps, python_string, scan_expression,
};
pub use profiler::{ColumnProfile, profile, profile_column, profile_frame};

use crate::state::history::HistoryStack;

/// Errors produced by the headless engine.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// A transform step is not valid.
    #[error("invalid transform: {0}")]
    InvalidStep(String),
    /// A page index is outside the result.
    #[error("page {page} is out of range (page count: {page_count})")]
    PageOutOfRange {
        /// Requested page.
        page: usize,
        /// Number of available pages.
        page_count: usize,
    },
    /// Another caller is already loading this page.
    #[error("page {page} is already being loaded")]
    PageInFlight {
        /// Requested page.
        page: usize,
    },
    /// The file extension is not supported.
    #[error("unsupported data source: {0}")]
    UnsupportedFormat(String),
    /// Polars returned an error.
    #[error(transparent)]
    Polars(#[from] polars::prelude::PolarsError),
    /// File access failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Any other engine error.
    #[error("{0}")]
    Other(String),
}

/// Result type used by the headless engine.
pub type EngineResult<T> = Result<T, EngineError>;

/// Supported input file formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    /// Comma-separated values.
    Csv,
    /// Tab-separated values.
    Tsv,
    /// Apache Parquet.
    Parquet,
}

impl SourceFormat {
    /// Detect the format from a file extension.
    pub fn from_path(path: &Path) -> EngineResult<Self> {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match extension.as_str() {
            "csv" => Ok(Self::Csv),
            "tsv" | "tab" => Ok(Self::Tsv),
            "parquet" | "pq" => Ok(Self::Parquet),
            other => Err(EngineError::UnsupportedFormat(if other.is_empty() {
                path.display().to_string()
            } else {
                format!("{other} ({})", path.display())
            })),
        }
    }

    /// Default field delimiter for delimited formats.
    pub fn delimiter(self) -> Option<u8> {
        match self {
            Self::Csv => Some(b','),
            Self::Tsv => Some(b'\t'),
            Self::Parquet => None,
        }
    }

    /// Human-readable name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Parquet => "Parquet",
        }
    }
}

/// One column in the active schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    /// Column name.
    pub name: String,
    /// Polars data type rendered as text.
    pub dtype: String,
}

/// How an export was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportMode {
    /// The streaming engine wrote the file directly.
    Streaming,
    /// The streaming engine failed and the frame was materialized first.
    EagerFallback,
}

/// Result of a CSV or Parquet export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    /// Written file.
    pub path: PathBuf,
    /// Number of rows in the exported result.
    pub rows: usize,
    /// How the file was written.
    pub mode: ExportMode,
    /// Error from the streaming attempt when a fallback happened.
    pub fallback_reason: Option<String>,
}

/// A loaded dataset with lazy transforms, history and paged access.
///
/// Opening a dataset only builds a lazy scan and reads its schema. It never
/// computes the exact row count; call [`DatasetEngine::exact_row_count`] from a
/// background task when the UI needs that number.
///
/// Cloning is cheap: the lazy plan, the history and the cached pages are shared
/// or copied by [`Arc`], so a clone can run an export on a background thread.
#[derive(Clone)]
pub struct DatasetEngine {
    path: PathBuf,
    format: SourceFormat,
    delimiter: u8,
    has_header: bool,
    base: LazyFrame,
    schema: Vec<ColumnInfo>,
    history: HistoryStack<TransformStep>,
    page_cache: PageCache,
}

impl DatasetEngine {
    /// Open a CSV, TSV or Parquet file based on its extension.
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        let format = SourceFormat::from_path(path)?;
        match format {
            SourceFormat::Csv => Self::open_csv(path),
            SourceFormat::Tsv => Self::open_tsv(path),
            SourceFormat::Parquet => Self::open_parquet(path),
        }
    }

    /// Open a CSV file with a header row.
    pub fn open_csv(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        Self::open_delimited(path, SourceFormat::Csv, b',', true)
    }

    /// Open a TSV file with a header row.
    pub fn open_tsv(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        Self::open_delimited(path, SourceFormat::Tsv, b'\t', true)
    }

    /// Open a delimited file with explicit options.
    pub fn open_delimited(
        path: impl AsRef<Path>,
        format: SourceFormat,
        delimiter: u8,
        has_header: bool,
    ) -> anyhow::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let reference = PlRefPath::try_from_path(&path)?;
        let base = LazyCsvReader::new(reference)
            .with_has_header(has_header)
            .with_separator(delimiter)
            .finish()?;
        Self::from_base(path, format, delimiter, has_header, base)
    }

    /// Open a Parquet file.
    pub fn open_parquet(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let reference = PlRefPath::try_from_path(&path)?;
        let base = LazyFrame::scan_parquet(reference, ScanArgsParquet::default())?;
        Self::from_base(path, SourceFormat::Parquet, b',', true, base)
    }

    fn from_base(
        path: PathBuf,
        format: SourceFormat,
        delimiter: u8,
        has_header: bool,
        base: LazyFrame,
    ) -> anyhow::Result<Self> {
        let schema = schema_of(&base)?;
        Ok(Self {
            path,
            format,
            delimiter,
            has_header,
            base,
            schema,
            history: HistoryStack::new(),
            page_cache: PageCache::with_default_capacity(),
        })
    }

    /// Source file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Source format.
    pub fn format(&self) -> SourceFormat {
        self.format
    }

    /// Field delimiter used for delimited sources.
    pub fn delimiter(&self) -> u8 {
        self.delimiter
    }

    /// Whether a delimited source has a header row.
    pub fn has_header(&self) -> bool {
        self.has_header
    }

    /// The untouched lazy scan.
    pub fn base_frame(&self) -> LazyFrame {
        self.base.clone()
    }

    /// The untouched lazy scan.
    pub fn base_lazy_frame(&self) -> LazyFrame {
        self.base.clone()
    }

    /// The active lazy frame: base scan plus every enabled step.
    pub fn active_frame(&self) -> EngineResult<LazyFrame> {
        compile_steps(self.base.clone(), self.history.applied())
    }

    /// The active schema after enabled transforms.
    pub fn schema(&self) -> &[ColumnInfo] {
        &self.schema
    }

    /// The active schema after enabled transforms.
    pub fn active_schema(&self) -> &[ColumnInfo] {
        &self.schema
    }

    /// Column names in schema order.
    pub fn column_names(&self) -> Vec<String> {
        self.schema
            .iter()
            .map(|column| column.name.clone())
            .collect()
    }

    /// Find a column by name.
    pub fn column(&self, name: &str) -> Option<&ColumnInfo> {
        self.schema.iter().find(|column| column.name == name)
    }

    /// Position of a column in the active schema.
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.schema.iter().position(|column| column.name == name)
    }

    /// Exact number of rows after enabled transforms.
    ///
    /// This runs a lazy count query and materializes one row. Call it from a
    /// background task, not from the open or paging path.
    pub fn exact_row_count(&self) -> EngineResult<usize> {
        count_rows(self.active_frame()?)
    }

    /// Exact number of pages. An empty dataset still has one empty page.
    ///
    /// This computes the exact row count; call it from a background task.
    pub fn exact_page_count(&self) -> EngineResult<usize> {
        Ok(self.exact_row_count()?.div_ceil(PAGE_SIZE).max(1))
    }

    /// Return `true` when the active result has no rows.
    ///
    /// This computes the exact row count; call it from a background task.
    pub fn is_empty(&self) -> EngineResult<bool> {
        Ok(self.exact_row_count()? == 0)
    }

    /// Page index for a row, without checking whether the row exists.
    pub fn page_for_row(&self, row: usize) -> usize {
        row / PAGE_SIZE
    }

    /// Transform history.
    pub fn history(&self) -> &HistoryStack<TransformStep> {
        &self.history
    }

    /// All history entries, including disabled and redoable entries.
    pub fn entries(&self) -> &[TransformStep] {
        self.history.entries()
    }

    /// The applied steps in application order.
    pub fn applied_steps(&self) -> &[TransformStep] {
        self.history.applied()
    }

    /// Clone of the enabled steps in application order.
    pub fn enabled_steps(&self) -> Vec<TransformStep> {
        self.history
            .applied()
            .iter()
            .filter(|step| step.is_enabled())
            .cloned()
            .collect()
    }

    /// Page cache.
    pub fn page_cache(&self) -> &PageCache {
        &self.page_cache
    }

    /// Mutable page cache.
    pub fn page_cache_mut(&mut self) -> &mut PageCache {
        &mut self.page_cache
    }

    /// Append and apply a transform.
    ///
    /// The step is validated against the active schema before it enters
    /// history. If validation fails, the history and engine state are
    /// unchanged. No row count is computed.
    pub fn add_step(&mut self, step: TransformStep) -> anyhow::Result<()> {
        step.validate()?;
        let preceding = self.history.applied();
        let mut frame = compile_steps(self.base.clone(), preceding)?;
        let schema = frame.collect_schema()?;
        step.apply_with_schema(frame, &schema).map(|_| ())?;

        let mut steps = preceding.to_vec();
        steps.push(step.clone());
        let schema = self.evaluate_schema(&steps)?;
        self.history.push(step);
        self.commit(schema);
        Ok(())
    }

    /// Undo the last applied step.
    ///
    /// Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> anyhow::Result<bool> {
        if !self.history.can_undo() {
            return Ok(false);
        }
        let mut steps = self.history.applied().to_vec();
        steps.pop();
        let schema = self.evaluate_schema(&steps)?;
        self.history.undo();
        self.commit(schema);
        Ok(true)
    }

    /// Redo the next redoable step.
    ///
    /// Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> anyhow::Result<bool> {
        if !self.history.can_redo() {
            return Ok(false);
        }
        let mut steps = self.history.applied().to_vec();
        steps.push(self.history.pending()[0].clone());
        let schema = self.evaluate_schema(&steps)?;
        self.history.redo();
        self.commit(schema);
        Ok(true)
    }

    /// Enable or disable an applied step.
    ///
    /// Returns `false` when the index does not point at an applied step or
    /// the flag is already at the requested value.
    pub fn set_step_enabled(&mut self, index: usize, enabled: bool) -> anyhow::Result<bool> {
        if index >= self.history.applied_len() {
            return Ok(false);
        }
        if self.history.applied()[index].is_enabled() == enabled {
            return Ok(false);
        }
        let mut steps = self.history.applied().to_vec();
        steps[index].set_enabled(enabled);
        let schema = self.evaluate_schema(&steps)?;
        self.history.set_enabled(index, enabled);
        self.commit(schema);
        Ok(true)
    }

    /// Toggle an applied step.
    pub fn toggle_step(&mut self, index: usize) -> anyhow::Result<bool> {
        let Some(step) = self.history.applied().get(index) else {
            return Ok(false);
        };
        let enabled = step.is_enabled();
        self.set_step_enabled(index, !enabled)
    }

    /// Remove an applied step.
    pub fn remove_step(&mut self, index: usize) -> anyhow::Result<bool> {
        if index >= self.history.applied_len() {
            return Ok(false);
        }
        let mut steps = self.history.applied().to_vec();
        steps.remove(index);
        let schema = self.evaluate_schema(&steps)?;
        self.history.remove_applied(index);
        self.commit(schema);
        Ok(true)
    }

    /// Alias for [`DatasetEngine::remove_step`].
    pub fn delete_step(&mut self, index: usize) -> anyhow::Result<bool> {
        self.remove_step(index)
    }

    /// Move an applied step to another applied position.
    ///
    /// Returns `false` when either index is not applied or the indexes are
    /// equal. The redo branch is preserved.
    pub fn move_step(&mut self, from: usize, to: usize) -> anyhow::Result<bool> {
        let applied_len = self.history.applied_len();
        if from >= applied_len || to >= applied_len || from == to {
            return Ok(false);
        }
        let mut steps = self.history.applied().to_vec();
        let step = steps.remove(from);
        steps.insert(to, step);
        let schema = self.evaluate_schema(&steps)?;
        self.history.move_applied(from, to);
        self.commit(schema);
        Ok(true)
    }

    /// Alias for [`DatasetEngine::move_step`].
    pub fn reorder_step(&mut self, from: usize, to: usize) -> anyhow::Result<bool> {
        self.move_step(from, to)
    }

    /// Load one page with the 12-entry LRU cache.
    ///
    /// Page 0 loads without any row count. A page above zero that returns no
    /// rows is reported as out of range.
    pub fn load_page(&mut self, page: usize) -> anyhow::Result<Arc<DataFrame>> {
        if let Some(frame) = self.page_cache.get(page) {
            return Ok(frame);
        }
        if !self.page_cache.begin_load(page) {
            bail!(EngineError::PageInFlight { page });
        }

        let Some(offset) = page.checked_mul(PAGE_SIZE) else {
            self.page_cache.cancel_load(page);
            bail!(EngineError::PageOutOfRange {
                page,
                page_count: page,
            });
        };
        if offset > i64::MAX as usize {
            self.page_cache.cancel_load(page);
            bail!(EngineError::PageOutOfRange {
                page,
                page_count: page,
            });
        }

        let loaded = self.active_frame().and_then(|frame| {
            frame
                .slice(offset as i64, PAGE_SIZE as IdxSize)
                .collect()
                .map_err(EngineError::from)
        });

        match loaded {
            Ok(frame) => {
                if frame.height() == 0 && page > 0 {
                    self.page_cache.cancel_load(page);
                    bail!(EngineError::PageOutOfRange {
                        page,
                        page_count: page,
                    });
                }
                let frame = Arc::new(frame);
                self.page_cache.finish_load(page, Arc::clone(&frame));
                Ok(frame)
            }
            Err(error) => {
                self.page_cache.cancel_load(page);
                Err(error.into())
            }
        }
    }

    /// Collect an arbitrary row window without using the page cache.
    pub fn rows(&self, offset: usize, length: usize) -> anyhow::Result<DataFrame> {
        Ok(self
            .active_frame()?
            .slice(offset as i64, length as IdxSize)
            .collect()?)
    }

    /// Collect the full active result.
    pub fn collect(&self) -> anyhow::Result<DataFrame> {
        Ok(self.active_frame()?.collect()?)
    }

    /// Profile one column of the active result with a lazy aggregate query.
    pub fn profile(&self, column: &str) -> anyhow::Result<ColumnProfile> {
        Ok(profile_column(&self.active_frame()?, column)?)
    }

    /// Profile every column of the active result with lazy aggregate queries.
    pub fn profile_all(&self) -> anyhow::Result<Vec<ColumnProfile>> {
        Ok(profile_frame(&self.active_frame()?)?)
    }

    /// Export the active result as CSV.
    pub fn export_csv(&self, path: impl AsRef<Path>) -> anyhow::Result<ExportReport> {
        let path = path.as_ref().to_path_buf();
        let frame = self.active_frame()?;
        let rows = count_rows(frame.clone())?;
        match streaming_csv(frame.clone(), &path) {
            Ok(()) => Ok(ExportReport {
                path,
                rows,
                mode: ExportMode::Streaming,
                fallback_reason: None,
            }),
            Err(stream_error) => {
                let mut frame = frame.collect()?;
                let file = File::create(&path)?;
                let mut writer = BufWriter::new(file);
                CsvWriter::new(&mut writer).finish(&mut frame)?;
                writer.flush()?;
                Ok(ExportReport {
                    path,
                    rows,
                    mode: ExportMode::EagerFallback,
                    fallback_reason: Some(stream_error.to_string()),
                })
            }
        }
    }

    /// Export the active result as Parquet.
    pub fn export_parquet(&self, path: impl AsRef<Path>) -> anyhow::Result<ExportReport> {
        let path = path.as_ref().to_path_buf();
        let frame = self.active_frame()?;
        let rows = count_rows(frame.clone())?;
        match streaming_parquet(frame.clone(), &path) {
            Ok(()) => Ok(ExportReport {
                path,
                rows,
                mode: ExportMode::Streaming,
                fallback_reason: None,
            }),
            Err(stream_error) => {
                let mut frame = frame.collect()?;
                let file = File::create(&path)?;
                let mut writer = BufWriter::new(file);
                ParquetWriter::new(&mut writer).finish(&mut frame)?;
                writer.flush()?;
                Ok(ExportReport {
                    path,
                    rows,
                    mode: ExportMode::EagerFallback,
                    fallback_reason: Some(stream_error.to_string()),
                })
            }
        }
    }

    /// Generate a standalone Python Polars script for the enabled steps.
    pub fn to_python_polars_code(&self) -> String {
        Pipeline::from_steps(self.enabled_steps()).to_python_for_format(&self.path, self.format)
    }

    /// Alias for [`DatasetEngine::to_python_polars_code`].
    pub fn to_python(&self) -> String {
        self.to_python_polars_code()
    }

    /// Python expression that lazily scans this dataset.
    pub fn source_python_expr(&self) -> String {
        scan_expression(&self.path, self.format)
    }

    fn evaluate_schema(&self, steps: &[TransformStep]) -> EngineResult<Vec<ColumnInfo>> {
        schema_of(&compile_steps(self.base.clone(), steps)?)
    }

    fn commit(&mut self, schema: Vec<ColumnInfo>) {
        self.schema = schema;
        self.page_cache.clear_all();
    }
}

fn schema_of(frame: &LazyFrame) -> EngineResult<Vec<ColumnInfo>> {
    let mut frame = frame.clone();
    let schema = frame.collect_schema()?;
    Ok(schema
        .iter()
        .map(|(name, dtype)| ColumnInfo {
            name: name.to_string(),
            dtype: dtype.to_string(),
        })
        .collect())
}

fn count_rows(frame: LazyFrame) -> EngineResult<usize> {
    #[cfg(test)]
    record_exact_count();
    let frame = frame.select([len().alias("__rows")]).collect()?;
    let value = frame.column("__rows")?.get(0)?;
    value
        .try_extract::<usize>()
        .map_err(|_| EngineError::Other(format!("unexpected row count value: {value:?}")))
}

fn sink_target(path: &Path) -> PolarsResult<SinkTarget> {
    Ok(SinkTarget::Path(PlRefPath::try_from_path(path)?))
}

fn streaming_csv(frame: LazyFrame, path: &Path) -> anyhow::Result<()> {
    let sink = frame.sink(
        SinkDestination::File {
            target: sink_target(path)?,
        },
        FileWriteFormat::Csv(CsvWriterOptions::default()),
        UnifiedSinkArgs::default(),
    )?;
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        sink.collect_with_engine(Engine::Streaming)
    }));
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(EngineError::Other("the streaming CSV engine panicked".to_string()).into()),
    }
}

fn streaming_parquet(frame: LazyFrame, path: &Path) -> anyhow::Result<()> {
    let sink = frame.sink(
        SinkDestination::File {
            target: sink_target(path)?,
        },
        FileWriteFormat::Parquet(Arc::new(ParquetWriteOptions::default())),
        UnifiedSinkArgs::default(),
    )?;
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        sink.collect_with_engine(Engine::Streaming)
    }));
    match result {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => {
            Err(EngineError::Other("the streaming Parquet engine panicked".to_string()).into())
        }
    }
}

#[cfg(test)]
thread_local! {
    static EXACT_COUNT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_exact_count() {
    EXACT_COUNT_CALLS.with(|calls| calls.set(calls.get() + 1));
}

#[cfg(test)]
fn exact_count_calls() -> usize {
    EXACT_COUNT_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_exact_count() {
    EXACT_COUNT_CALLS.with(|calls| calls.set(0));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_file(directory: &TempDir, name: &str, contents: &str) -> PathBuf {
        let path = directory.path().join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    fn sample_csv(directory: &TempDir) -> PathBuf {
        write_file(
            directory,
            "people.csv",
            "name,score,dept\nAlice,10,eng\nBob,20,eng\nCara,30,sales\nDan,40,sales\nEve,,\n",
        )
    }

    fn large_csv(directory: &TempDir, rows: usize) -> PathBuf {
        let mut csv = String::from("id\n");
        for id in 0..rows {
            csv.push_str(&format!("{id}\n"));
        }
        write_file(directory, "large.csv", &csv)
    }

    fn parquet_file(directory: &TempDir, name: &str) -> PathBuf {
        let path = directory.path().join(name);
        let mut frame = df!(
            "name" => &["Alice", "Bob", "Cara"],
            "score" => &[10i64, 20, 30],
            "dept" => &["eng", "eng", "sales"],
        )
        .unwrap();
        let file = File::create(&path).unwrap();
        ParquetWriter::new(file).finish(&mut frame).unwrap();
        path
    }

    #[test]
    fn engine_is_send_and_sync_for_background_tasks() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DatasetEngine>();
    }

    #[test]
    fn open_builds_schema_and_page_zero_without_counting_rows() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        assert_eq!(engine.format(), SourceFormat::Csv);
        assert_eq!(engine.delimiter(), b',');
        assert!(engine.has_header());
        assert_eq!(
            engine.column_names(),
            vec!["name".to_string(), "score".to_string(), "dept".to_string()]
        );
        assert_eq!(engine.column("name").unwrap().dtype, "str");
        assert_eq!(engine.column("score").unwrap().dtype, "i64");
        assert_eq!(engine.column_index("dept"), Some(2));
        assert_eq!(engine.column_index("missing"), None);
        assert_eq!(exact_count_calls(), 0);

        let mut active = engine.active_frame().unwrap();
        assert_eq!(active.collect_schema().unwrap().len(), 3);
        assert_eq!(engine.base_lazy_frame().collect_schema().unwrap().len(), 3);

        let page = engine.load_page(0).unwrap();
        assert_eq!(page.height(), 5);
        assert_eq!(exact_count_calls(), 0);

        assert_eq!(engine.exact_row_count().unwrap(), 5);
        assert_eq!(exact_count_calls(), 1);
    }

    #[test]
    fn exact_count_is_a_separate_on_demand_query() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        engine
            .add_step(TransformStep::filter("score", FilterOp::Gte, "20"))
            .unwrap();
        assert_eq!(exact_count_calls(), 0);
        assert_eq!(engine.exact_row_count().unwrap(), 3);
        assert_eq!(engine.exact_page_count().unwrap(), 1);

        engine
            .add_step(TransformStep::filter("dept", FilterOp::Eq, "eng"))
            .unwrap();
        assert_eq!(engine.exact_row_count().unwrap(), 1);
        assert!(!engine.is_empty().unwrap());
        assert_eq!(exact_count_calls(), 4);
    }

    #[test]
    fn a_filter_can_produce_an_empty_page_zero() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::filter("score", FilterOp::Gt, "1000"))
            .unwrap();

        assert_eq!(engine.exact_row_count().unwrap(), 0);
        assert_eq!(engine.exact_page_count().unwrap(), 1);
        assert!(engine.is_empty().unwrap());
        assert_eq!(engine.load_page(0).unwrap().height(), 0);
        assert!(engine.load_page(1).is_err());
    }

    #[test]
    fn mutations_and_paging_never_compute_the_exact_count() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 1001);
        let mut engine = DatasetEngine::open(&path).unwrap();

        engine.load_page(0).unwrap();
        engine
            .add_step(TransformStep::filter("id", FilterOp::Lt, "600"))
            .unwrap();
        engine.toggle_step(0).unwrap();
        engine.toggle_step(0).unwrap();
        engine.add_step(TransformStep::sort("id", true)).unwrap();
        engine.move_step(0, 1).unwrap();
        engine.undo().unwrap();
        engine.redo().unwrap();
        engine.remove_step(0).unwrap();
        engine.load_page(0).unwrap();

        assert_eq!(exact_count_calls(), 0);
        assert_eq!(engine.exact_row_count().unwrap(), 600);
        assert_eq!(exact_count_calls(), 1);
    }

    #[test]
    fn opens_tsv() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = write_file(
            &directory,
            "people.tsv",
            "name\tscore\nAlice\t10\nBob\t20\n",
        );
        let mut engine = DatasetEngine::open(&path).unwrap();

        assert_eq!(engine.format(), SourceFormat::Tsv);
        assert_eq!(engine.delimiter(), b'\t');
        assert_eq!(engine.column_names(), vec!["name", "score"]);
        assert_eq!(engine.load_page(0).unwrap().height(), 2);
        assert_eq!(exact_count_calls(), 0);
    }

    #[test]
    fn opens_parquet_without_counting_rows() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = parquet_file(&directory, "people.parquet");
        let mut engine = DatasetEngine::open(&path).unwrap();

        assert_eq!(engine.format(), SourceFormat::Parquet);
        assert_eq!(engine.column_names(), vec!["name", "score", "dept"]);
        assert_eq!(engine.load_page(0).unwrap().height(), 3);
        assert_eq!(exact_count_calls(), 0);
        assert_eq!(engine.exact_row_count().unwrap(), 3);
    }

    #[test]
    fn rejects_unknown_extension() {
        let directory = TempDir::new().unwrap();
        let path = write_file(&directory, "people.txt", "a\n1\n");
        let error = match DatasetEngine::open(&path) {
            Ok(_) => panic!("expected an error for a .txt file"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("txt"));
    }

    #[test]
    fn empty_delimited_file_has_one_empty_page() {
        let directory = TempDir::new().unwrap();
        let path = write_file(&directory, "empty.csv", "name,score\n");
        let mut engine = DatasetEngine::open(&path).unwrap();
        assert_eq!(engine.exact_row_count().unwrap(), 0);
        assert_eq!(engine.exact_page_count().unwrap(), 1);
        assert!(engine.is_empty().unwrap());
        assert_eq!(engine.load_page(0).unwrap().height(), 0);
        assert_eq!(engine.page_for_row(0), 0);
    }

    #[test]
    fn add_undo_redo_move_the_cursor() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        engine
            .add_step(TransformStep::filter("score", FilterOp::Gt, "20"))
            .unwrap();
        assert_eq!(engine.history().applied_len(), 1);
        assert_eq!(engine.history().redo_len(), 0);

        assert!(engine.undo().unwrap());
        assert_eq!(engine.history().applied_len(), 0);
        assert_eq!(engine.history().redo_len(), 1);
        assert_eq!(engine.exact_row_count().unwrap(), 5);

        assert!(engine.redo().unwrap());
        assert_eq!(engine.history().applied_len(), 1);
        assert_eq!(engine.exact_row_count().unwrap(), 2);
        assert!(!engine.redo().unwrap());
        assert!(engine.undo().unwrap());
        assert!(!engine.undo().unwrap());

        // A new step after undo discards the redo branch.
        engine.add_step(TransformStep::sort("score", true)).unwrap();
        assert_eq!(engine.history().redo_len(), 0);
        assert_eq!(engine.history().applied_len(), 1);
    }

    #[test]
    fn toggle_delete_and_reorder_are_cursor_safe() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        engine
            .add_step(TransformStep::filter("score", FilterOp::Gte, "20"))
            .unwrap();
        engine.add_step(TransformStep::sort("score", true)).unwrap();
        engine.add_step(TransformStep::drop_column("name")).unwrap();
        assert_eq!(engine.history().applied_len(), 3);

        // Move the drop step to the front.
        assert!(engine.move_step(2, 0).unwrap());
        assert!(matches!(
            engine.applied_steps()[0],
            TransformStep::DropColumn { .. }
        ));
        assert_eq!(engine.column_names(), vec!["score", "dept"]);

        // Delete the drop step. It leaves history entirely.
        assert!(engine.delete_step(0).unwrap());
        assert_eq!(engine.history().applied_len(), 2);
        assert_eq!(engine.entries().len(), 2);
        assert_eq!(engine.column_names(), vec!["name", "score", "dept"]);

        // Undo and redo only move the cursor.
        assert!(engine.undo().unwrap());
        assert_eq!(engine.history().applied_len(), 1);
        assert!(engine.redo().unwrap());
        assert_eq!(engine.history().applied_len(), 2);

        // Toggle the sort off; rows keep their source order.
        assert!(engine.toggle_step(1).unwrap());
        assert!(!engine.applied_steps()[1].is_enabled());
        assert_eq!(engine.enabled_steps().len(), 1);
        assert_eq!(engine.exact_row_count().unwrap(), 3);

        assert!(!engine.move_step(5, 0).unwrap());
        assert!(!engine.delete_step(9).unwrap());
        assert!(!engine.toggle_step(9).unwrap());
    }

    #[test]
    fn schema_tracks_cast_rename_and_drop() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        engine
            .add_step(TransformStep::cast_column("score", SimpleDType::Float64))
            .unwrap();
        assert_eq!(engine.column("score").unwrap().dtype, "f64");

        engine
            .add_step(TransformStep::rename_column("dept", "department"))
            .unwrap();
        assert!(engine.column("dept").is_none());
        assert_eq!(engine.column("department").unwrap().dtype, "str");

        engine.add_step(TransformStep::drop_column("name")).unwrap();
        assert_eq!(engine.column_names(), vec!["score", "department"]);

        assert!(engine.undo().unwrap());
        assert_eq!(engine.column_names(), vec!["name", "score", "department"]);
        assert!(engine.undo().unwrap());
        assert_eq!(engine.column("score").unwrap().dtype, "f64");
        assert!(engine.undo().unwrap());
        assert_eq!(engine.column("score").unwrap().dtype, "i64");
    }

    #[test]
    fn invalid_steps_do_not_change_history() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        assert!(
            engine
                .add_step(TransformStep::drop_column("missing"))
                .is_err()
        );
        assert_eq!(engine.entries().len(), 0);
        assert_eq!(engine.column_names(), vec!["name", "score", "dept"]);

        assert!(
            engine
                .add_step(TransformStep::filter("score", FilterOp::Gt, "many"))
                .is_err()
        );
        assert_eq!(engine.entries().len(), 0);

        // Disabled steps are validated too.
        assert!(
            engine
                .add_step(TransformStep::drop_column("missing").with_enabled(false))
                .is_err()
        );
        assert_eq!(engine.entries().len(), 0);
    }

    #[test]
    fn group_by_schema_uses_generated_output_names() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::group_by(
                vec!["dept".to_string()],
                vec![
                    ("score".to_string(), AggFunc::Sum),
                    ("score".to_string(), AggFunc::Count),
                ],
            ))
            .unwrap();

        assert_eq!(
            engine.column_names(),
            vec!["dept", "score_sum", "score_count"]
        );
        assert_eq!(engine.exact_row_count().unwrap(), 3);

        let code = engine.to_python_polars_code();
        assert!(code.contains(".alias(\"score_sum\")"));
        assert!(code.contains(".alias(\"score_count\")"));
    }

    #[test]
    fn page_slicing_uses_500_rows_and_loads_without_a_count() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 1001);
        let mut engine = DatasetEngine::open(&path).unwrap();

        let first = engine.load_page(0).unwrap();
        assert_eq!(first.height(), PAGE_SIZE);
        assert_eq!(first.column("id").unwrap().i64().unwrap().get(0), Some(0));

        let first_again = engine.load_page(0).unwrap();
        assert!(Arc::ptr_eq(&first, &first_again));

        let second = engine.load_page(1).unwrap();
        assert_eq!(second.height(), PAGE_SIZE);
        assert_eq!(
            second.column("id").unwrap().i64().unwrap().get(0),
            Some(500)
        );

        let last = engine.load_page(2).unwrap();
        assert_eq!(last.height(), 1);
        assert_eq!(last.column("id").unwrap().i64().unwrap().get(0), Some(1000));

        assert!(engine.load_page(3).is_err());
        assert_eq!(engine.page_for_row(0), 0);
        assert_eq!(engine.page_for_row(499), 0);
        assert_eq!(engine.page_for_row(500), 1);
        assert_eq!(engine.page_for_row(1000), 2);
        assert_eq!(exact_count_calls(), 0);
    }

    #[test]
    fn page_slicing_reflects_filters() {
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 1001);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::filter("id", FilterOp::Lt, "600"))
            .unwrap();

        assert_eq!(engine.load_page(0).unwrap().height(), 500);
        let last = engine.load_page(1).unwrap();
        assert_eq!(last.height(), 100);
        assert_eq!(last.column("id").unwrap().i64().unwrap().get(99), Some(599));
        assert_eq!(engine.exact_page_count().unwrap(), 2);
    }

    #[test]
    fn page_cache_keeps_twelve_pages() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, PAGE_SIZE * 14);
        let mut engine = DatasetEngine::open(&path).unwrap();

        for page in 0..PAGE_CACHE_CAPACITY {
            engine.load_page(page).unwrap();
        }
        assert_eq!(engine.page_cache().len(), PAGE_CACHE_CAPACITY);

        engine.load_page(PAGE_CACHE_CAPACITY).unwrap();
        assert_eq!(engine.page_cache().len(), PAGE_CACHE_CAPACITY);
        assert!(!engine.page_cache().contains(0));
        assert!(engine.page_cache().contains(PAGE_CACHE_CAPACITY));
        assert_eq!(exact_count_calls(), 0);
    }

    #[test]
    fn in_flight_pages_reject_a_second_load() {
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 1001);
        let mut engine = DatasetEngine::open(&path).unwrap();

        assert!(engine.page_cache_mut().begin_load(1));
        let error = engine.load_page(1).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<EngineError>(),
            Some(EngineError::PageInFlight { page: 1 })
        ));
        assert!(engine.page_cache().is_in_flight(1));

        assert!(engine.page_cache_mut().cancel_load(1));
        assert_eq!(engine.load_page(1).unwrap().height(), PAGE_SIZE);
    }

    #[test]
    fn rows_window_ignores_page_cache() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let engine = DatasetEngine::open(&path).unwrap();
        let frame = engine.rows(1, 2).unwrap();
        assert_eq!(frame.height(), 2);
        assert_eq!(
            frame
                .column("name")
                .unwrap()
                .str()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some("Bob"), Some("Cara")]
        );
        assert!(engine.page_cache().is_empty());
        assert_eq!(engine.collect().unwrap().height(), 5);
    }

    #[test]
    fn profiles_are_lazy_and_do_not_count_rows() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();

        let profile = engine.profile("score").unwrap();
        assert_eq!(profile.rows, 5);
        assert_eq!(profile.null_count, 1);
        assert!((profile.null_percentage - 20.0).abs() < f64::EPSILON);
        assert_eq!(profile.distinct, 5);
        assert_eq!(profile.min.as_deref(), Some("10"));
        assert_eq!(profile.max.as_deref(), Some("40"));
        assert_eq!(profile.mean, Some(25.0));

        let names = engine.profile("name").unwrap();
        assert_eq!(names.min.as_deref(), Some("Alice"));
        assert_eq!(names.max.as_deref(), Some("Eve"));
        assert_eq!(names.mean, None);

        let profiles = engine.profile_all().unwrap();
        assert_eq!(profiles.len(), 3);
        assert_eq!(profiles[0].column, "name");
        assert_eq!(exact_count_calls(), 0);

        engine
            .add_step(TransformStep::filter("score", FilterOp::Gte, "20"))
            .unwrap();
        let filtered = engine.profile("score").unwrap();
        assert_eq!(filtered.rows, 3);
        assert_eq!(filtered.null_count, 0);
        assert_eq!(filtered.min.as_deref(), Some("20"));
        assert_eq!(filtered.mean, Some(30.0));
        assert_eq!(exact_count_calls(), 0);
    }

    #[test]
    fn cloning_an_engine_shares_cached_pages() {
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 1001);
        let mut engine = DatasetEngine::open(&path).unwrap();
        let page = engine.load_page(0).unwrap();

        let mut clone = engine.clone();
        let cloned_page = clone.page_cache().peek(0).unwrap();
        assert!(Arc::ptr_eq(&page, cloned_page));
        assert_eq!(clone.column_names(), engine.column_names());

        clone
            .add_step(TransformStep::filter("id", FilterOp::Lt, "10"))
            .unwrap();
        assert_eq!(clone.applied_steps().len(), 1);
        assert!(engine.applied_steps().is_empty());
        assert_eq!(clone.exact_row_count().unwrap(), 10);
    }

    #[test]
    fn opens_100k_rows_lazily_and_pages_across_the_file() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let path = large_csv(&directory, 100_000);
        let mut engine = DatasetEngine::open(&path).unwrap();

        // Opening reads the schema only: no row count and no collected page.
        assert_eq!(exact_count_calls(), 0);
        assert!(engine.page_cache().is_empty());

        let first = engine.load_page(0).unwrap();
        assert_eq!(first.height(), PAGE_SIZE);
        assert_eq!(first.column("id").unwrap().i64().unwrap().get(0), Some(0));

        let middle = engine.load_page(100).unwrap();
        assert_eq!(middle.height(), PAGE_SIZE);
        assert_eq!(
            middle.column("id").unwrap().i64().unwrap().get(0),
            Some(50_000)
        );

        // 100,000 rows fill 200 pages exactly.
        let last = engine.load_page(199).unwrap();
        assert_eq!(last.height(), PAGE_SIZE);
        assert_eq!(
            last.column("id").unwrap().i64().unwrap().get(PAGE_SIZE - 1),
            Some(99_999)
        );
        assert!(engine.load_page(200).is_err());
        assert_eq!(exact_count_calls(), 0);

        // The exact count is an explicit call, not part of opening or paging.
        assert_eq!(engine.exact_row_count().unwrap(), 100_000);
        assert_eq!(exact_count_calls(), 1);
    }

    #[test]
    fn exports_csv_and_can_reopen() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::filter("dept", FilterOp::Eq, "eng"))
            .unwrap();

        let output = directory.path().join("export.csv");
        let report = engine.export_csv(&output).unwrap();
        assert_eq!(report.rows, 2);
        assert!(output.exists());
        assert!(matches!(
            report.mode,
            ExportMode::Streaming | ExportMode::EagerFallback
        ));

        let reopened = DatasetEngine::open(&output).unwrap();
        assert_eq!(reopened.exact_row_count().unwrap(), 2);
        assert_eq!(reopened.column_names(), vec!["name", "score", "dept"]);
    }

    #[test]
    fn exports_parquet_and_can_reopen() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::filter("score", FilterOp::Lte, "30"))
            .unwrap();

        let output = directory.path().join("export.parquet");
        let report = engine.export_parquet(&output).unwrap();
        assert_eq!(report.rows, 3);
        assert!(output.exists());

        let reopened = DatasetEngine::open(&output).unwrap();
        assert_eq!(reopened.exact_row_count().unwrap(), 3);
        assert_eq!(reopened.column_names(), vec!["name", "score", "dept"]);
    }

    #[test]
    fn python_code_is_scan_based_and_uses_enabled_steps() {
        let directory = TempDir::new().unwrap();
        let path = sample_csv(&directory);
        let mut engine = DatasetEngine::open(&path).unwrap();
        engine
            .add_step(TransformStep::filter("score", FilterOp::Gt, "20"))
            .unwrap();
        engine.add_step(TransformStep::sort("score", true)).unwrap();
        engine.set_step_enabled(1, false).unwrap();

        let code = engine.to_python_polars_code();
        assert!(code.contains("import polars as pl"));
        assert!(code.contains("pl.scan_csv("));
        assert!(code.contains(".filter(pl.col(\"score\") > 20)"));
        assert!(!code.contains(".sort("));
        assert!(code.contains(".collect()"));
        assert_eq!(
            engine.source_python_expr(),
            format!("pl.scan_csv({})", python_string(&path.to_string_lossy()))
        );
    }

    #[test]
    fn python_code_uses_tsv_and_parquet_scans() {
        let directory = TempDir::new().unwrap();
        let tsv = write_file(&directory, "people.tsv", "name\tscore\nAlice\t10\n");
        let engine = DatasetEngine::open(&tsv).unwrap();
        let code = engine.to_python_polars_code();
        assert!(code.contains("separator=\"\\t\""));

        let parquet = parquet_file(&directory, "people.parquet");
        let engine = DatasetEngine::open(&parquet).unwrap();
        let code = engine.to_python_polars_code();
        assert!(code.contains("pl.scan_parquet("));
    }

    #[test]
    fn python_code_escapes_paths() {
        let directory = TempDir::new().unwrap();
        let path = write_file(&directory, "quote\".csv", "a\n1\n");
        let engine = DatasetEngine::open(&path).unwrap();
        let code = engine.to_python_polars_code();
        assert!(code.contains("quote\\\""));
    }
}
