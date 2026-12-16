//! Headless data engine.
//!
//! Everything in this module is independent of GPUI and can run in tests or a
//! background worker. Queries run in DuckDB with a fixed memory limit.

pub mod cache;
pub mod pipeline;
pub mod profiler;
pub mod sql;
pub mod table;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;
use serde::{Deserialize, Serialize};

pub use cache::{PAGE_CACHE_CAPACITY, PAGE_SIZE, PageCache};
pub use pipeline::{
    AggFunc, FillStrategy, FilterOp, Pipeline, SimpleDType, TransformStep, aggregate_output_name,
    python_string,
};
pub use profiler::{ColumnProfile, is_numeric_type, profile_column};
pub use table::TablePage;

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
    /// DuckDB returned an error.
    #[error(transparent)]
    Duckdb(#[from] duckdb::Error),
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
    /// DuckDB data type rendered as text.
    pub dtype: String,
}

/// Result of a CSV or Parquet export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    /// Written file.
    pub path: PathBuf,
    /// Number of rows in the exported result.
    pub rows: usize,
}

/// A dataset with declarative transforms, history and paged access.
///
/// The engine holds no connection and no rows besides cached pages, so a
/// clone is cheap and can run an export on a background thread.
#[derive(Clone)]
pub struct DatasetEngine {
    path: PathBuf,
    format: SourceFormat,
    schema: Vec<ColumnInfo>,
    history: HistoryStack<TransformStep>,
    page_cache: PageCache,
}

impl DatasetEngine {
    /// Open a CSV, TSV or Parquet file based on its extension.
    ///
    /// Opening reads the schema only. It never counts rows.
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let format = SourceFormat::from_path(&path)?;
        if !path.is_file() {
            bail!(EngineError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} does not exist", path.display()),
            )));
        }
        let mut engine = Self {
            path,
            format,
            schema: Vec::new(),
            history: HistoryStack::new(),
            page_cache: PageCache::with_default_capacity(),
        };
        engine.schema = engine.evaluate_schema(&[])?;
        Ok(engine)
    }

    /// Source file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Source format.
    pub fn format(&self) -> SourceFormat {
        self.format
    }

    /// SQL for the active result: the source scan plus every enabled step.
    pub fn active_query(&self) -> EngineResult<String> {
        sql::compile_sql(&self.path, self.format, self.history.applied())
    }

    /// The active schema after enabled transforms.
    pub fn schema(&self) -> &[ColumnInfo] {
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

    /// Exact number of rows after enabled transforms. Call it from a
    /// background task.
    pub fn exact_row_count(&self) -> EngineResult<usize> {
        count_query(&self.active_query()?)
    }

    /// Exact number of pages. An empty dataset still has one empty page.
    pub fn exact_page_count(&self) -> EngineResult<usize> {
        Ok(self.exact_row_count()?.div_ceil(PAGE_SIZE).max(1))
    }

    /// Return `true` when the active result has no rows.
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
    /// The step is checked against the active schema before it enters
    /// history, also when it is disabled. If the check fails, the history and
    /// engine state are unchanged.
    pub fn add_step(&mut self, step: TransformStep) -> anyhow::Result<()> {
        step.validate()?;
        let preceding = self.history.applied().to_vec();
        self.check_step(&preceding, &step)?;

        let mut steps = preceding;
        steps.push(step.clone());
        let schema = self.evaluate_schema(&steps)?;
        self.history.push(step);
        self.commit(schema);
        Ok(())
    }

    /// Undo the last applied step.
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
    pub fn set_step_enabled(&mut self, index: usize, enabled: bool) -> anyhow::Result<bool> {
        if index >= self.history.applied_len()
            || self.history.applied()[index].is_enabled() == enabled
        {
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
    pub fn delete_step(&mut self, index: usize) -> anyhow::Result<bool> {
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

    /// Move an applied step to another applied position.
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

    /// Load one page with the LRU cache.
    ///
    /// A page above zero that returns no rows is reported as out of range.
    pub fn load_page(&mut self, page: usize) -> anyhow::Result<Arc<TablePage>> {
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

        match self.rows(offset, PAGE_SIZE) {
            Ok(frame) if frame.height() == 0 && page > 0 => {
                self.page_cache.cancel_load(page);
                bail!(EngineError::PageOutOfRange {
                    page,
                    page_count: page,
                })
            }
            Ok(frame) => {
                let frame = Arc::new(frame);
                self.page_cache.finish_load(page, Arc::clone(&frame));
                Ok(frame)
            }
            Err(error) => {
                self.page_cache.cancel_load(page);
                Err(error)
            }
        }
    }

    /// Read an arbitrary row window without the page cache.
    pub fn rows(&self, offset: usize, length: usize) -> anyhow::Result<TablePage> {
        Ok(page_query(&self.active_query()?, offset, length)?)
    }

    /// Profile one column of the active result with one aggregate query.
    pub fn profile(&self, column: &str) -> anyhow::Result<ColumnProfile> {
        let info = self
            .column(column)
            .ok_or_else(|| EngineError::InvalidStep(format!("unknown column '{column}'")))?;
        Ok(profile_column(
            &self.active_query()?,
            &info.name,
            &info.dtype,
        )?)
    }

    /// Profile every column of the active result.
    pub fn profile_all(&self) -> anyhow::Result<Vec<ColumnProfile>> {
        let query = self.active_query()?;
        Ok(self
            .schema
            .iter()
            .map(|info| profile_column(&query, &info.name, &info.dtype))
            .collect::<EngineResult<Vec<_>>>()?)
    }

    /// Export the active result as CSV.
    pub fn export_csv(&self, path: impl AsRef<Path>) -> anyhow::Result<ExportReport> {
        self.export(path.as_ref(), "FORMAT csv, HEADER true")
    }

    /// Export the active result as Parquet.
    pub fn export_parquet(&self, path: impl AsRef<Path>) -> anyhow::Result<ExportReport> {
        self.export(path.as_ref(), "FORMAT parquet")
    }

    fn export(&self, path: &Path, options: &str) -> anyhow::Result<ExportReport> {
        let query = self.active_query()?;
        let connection = table::connect()?;
        let rows = connection.execute(
            &format!(
                "COPY ({query}) TO {} ({options})",
                sql::quote_literal(&path.to_string_lossy())
            ),
            [],
        )?;
        Ok(ExportReport {
            path: path.to_path_buf(),
            rows,
        })
    }

    /// A standalone DuckDB SQL script for the enabled steps.
    pub fn to_sql_script(&self) -> EngineResult<String> {
        sql::to_sql_script(&self.path, self.format, self.history.applied())
    }

    /// A standalone Python DuckDB script for the enabled steps.
    pub fn to_python_duckdb_code(&self) -> EngineResult<String> {
        sql::to_python_duckdb(&self.path, self.format, self.history.applied())
    }

    /// Both scripts in one text block for the clipboard.
    pub fn to_scripts(&self) -> EngineResult<String> {
        Ok(format!(
            "-- DuckDB SQL\n{}\n# Python (DuckDB)\n{}",
            self.to_sql_script()?,
            self.to_python_duckdb_code()?
        ))
    }

    /// Reject a step that DuckDB would accept but that is wrong for the user.
    fn check_step(&self, preceding: &[TransformStep], step: &TransformStep) -> EngineResult<()> {
        let schema = self.evaluate_schema(preceding)?;
        let dtype = |name: &str| {
            schema
                .iter()
                .find(|info| info.name == name)
                .map(|info| info.dtype.clone())
        };
        match step {
            TransformStep::Filter { col, op, value, .. }
                if op.needs_value() && *op != FilterOp::Contains =>
            {
                if let Some(found) = dtype(col) {
                    let check = format!("SELECT CAST({} AS {found})", sql::quote_literal(value));
                    if table::connect()?.execute_batch(&check).is_err() {
                        return Err(EngineError::InvalidStep(format!(
                            "cannot use '{value}' as a {found} value for '{col}'"
                        )));
                    }
                }
            }
            TransformStep::RenameColumn { to, .. } if dtype(to).is_some() => {
                return Err(EngineError::InvalidStep(format!(
                    "column '{to}' already exists"
                )));
            }
            TransformStep::FillNull {
                col,
                strategy: FillStrategy::Mean,
                ..
            } => {
                if let Some(found) = dtype(col)
                    && !is_numeric_type(&found)
                {
                    return Err(EngineError::InvalidStep(format!(
                        "mean fill needs a numeric column, but '{col}' is {found}"
                    )));
                }
            }
            _ => {}
        }

        let mut steps = preceding.to_vec();
        steps.push(step.clone().with_enabled(true));
        let query = sql::compile_sql(&self.path, self.format, &steps)?;
        let connection = table::connect()?;
        connection.execute_batch(&format!("SELECT * FROM ({query}) LIMIT 0"))?;
        Ok(())
    }

    fn evaluate_schema(&self, steps: &[TransformStep]) -> EngineResult<Vec<ColumnInfo>> {
        let query = sql::compile_sql(&self.path, self.format, steps)?;
        table::query_schema(&table::connect()?, &query)
    }

    fn commit(&mut self, schema: Vec<ColumnInfo>) {
        self.schema = schema;
        self.page_cache.clear_all();
    }
}

/// Exact row count of a query, on a new connection.
pub fn count_query(query: &str) -> EngineResult<usize> {
    #[cfg(test)]
    record_exact_count();
    table::query_count(&table::connect()?, query)
}

/// One row window of a query, on a new connection.
pub fn page_query(query: &str, offset: usize, length: usize) -> EngineResult<TablePage> {
    table::query_page(&table::connect()?, query, offset, length)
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

    fn parquet_file(directory: &TempDir) -> PathBuf {
        let path = directory.path().join("people.parquet");
        table::connect()
            .unwrap()
            .execute_batch(&format!(
                "COPY (SELECT * FROM (VALUES ('Alice', 10, 'eng'), ('Bob', 20, 'eng'), \
                 ('Cara', 30, 'sales')) t(name, score, dept)) TO {} (FORMAT parquet)",
                sql::quote_literal(&path.to_string_lossy())
            ))
            .unwrap();
        path
    }

    #[test]
    fn engine_is_send_and_sync_for_background_tasks() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DatasetEngine>();
    }

    #[test]
    fn open_reads_schema_and_page_zero_without_counting_rows() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();

        assert_eq!(engine.format(), SourceFormat::Csv);
        assert_eq!(engine.column_names(), vec!["name", "score", "dept"]);
        assert_eq!(engine.column("name").unwrap().dtype, "VARCHAR");
        assert_eq!(engine.column("score").unwrap().dtype, "BIGINT");
        assert_eq!(engine.column_index("dept"), Some(2));
        assert_eq!(engine.load_page(0).unwrap().height(), 5);
        assert_eq!(exact_count_calls(), 0);

        assert_eq!(engine.exact_row_count().unwrap(), 5);
        assert_eq!(exact_count_calls(), 1);
    }

    #[test]
    fn opens_tsv_and_parquet() {
        let directory = TempDir::new().unwrap();
        let tsv = write_file(
            &directory,
            "people.tsv",
            "name\tscore\nAlice\t10\nBob\t20\n",
        );
        let mut engine = DatasetEngine::open(&tsv).unwrap();
        assert_eq!(engine.column_names(), vec!["name", "score"]);
        assert_eq!(engine.load_page(0).unwrap().height(), 2);

        let mut engine = DatasetEngine::open(parquet_file(&directory)).unwrap();
        assert_eq!(engine.format(), SourceFormat::Parquet);
        assert_eq!(engine.load_page(0).unwrap().height(), 3);
        assert_eq!(engine.exact_row_count().unwrap(), 3);
    }

    #[test]
    fn rejects_unknown_extension() {
        let directory = TempDir::new().unwrap();
        let path = write_file(&directory, "people.txt", "a\n1\n");
        let error = DatasetEngine::open(&path).err().unwrap();
        assert!(error.to_string().contains("txt"));
    }

    #[test]
    fn filters_and_empty_pages() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        engine
            .add_step(TransformStep::filter("score", FilterOp::Gt, "1000"))
            .unwrap();
        assert_eq!(engine.exact_row_count().unwrap(), 0);
        assert_eq!(engine.exact_page_count().unwrap(), 1);
        assert_eq!(engine.load_page(0).unwrap().height(), 0);
        assert!(engine.load_page(1).is_err());
    }

    #[test]
    fn history_operations_move_the_cursor() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();

        engine
            .add_step(TransformStep::filter("score", FilterOp::Gte, "20"))
            .unwrap();
        engine.add_step(TransformStep::sort("score", true)).unwrap();
        engine.add_step(TransformStep::drop_column("name")).unwrap();
        assert!(engine.move_step(2, 0).unwrap());
        assert_eq!(engine.column_names(), vec!["score", "dept"]);
        assert!(engine.delete_step(0).unwrap());
        assert_eq!(engine.column_names(), vec!["name", "score", "dept"]);
        assert!(engine.undo().unwrap());
        assert_eq!(engine.exact_row_count().unwrap(), 3);
        assert!(engine.redo().unwrap());
        assert!(engine.toggle_step(0).unwrap());
        assert_eq!(engine.exact_row_count().unwrap(), 5);
        assert!(!engine.toggle_step(9).unwrap());
    }

    #[test]
    fn schema_tracks_cast_rename_and_drop() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        engine
            .add_step(TransformStep::cast_column("score", SimpleDType::Float64))
            .unwrap();
        assert_eq!(engine.column("score").unwrap().dtype, "DOUBLE");
        engine
            .add_step(TransformStep::rename_column("dept", "department"))
            .unwrap();
        assert!(engine.column("dept").is_none());
        engine.add_step(TransformStep::drop_column("name")).unwrap();
        assert_eq!(engine.column_names(), vec!["score", "department"]);
    }

    #[test]
    fn invalid_steps_do_not_change_history() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        for step in [
            TransformStep::drop_column("missing"),
            TransformStep::filter("score", FilterOp::Gt, "many"),
            TransformStep::filter("score", FilterOp::Contains, "1"),
            TransformStep::rename_column("score", "name"),
            TransformStep::fill_null("name", FillStrategy::Mean),
            TransformStep::drop_column("missing").with_enabled(false),
        ] {
            assert!(engine.add_step(step.clone()).is_err(), "{step:?}");
        }
        assert_eq!(engine.entries().len(), 0);
    }

    #[test]
    fn pages_use_500_rows_and_the_cache() {
        reset_exact_count();
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(large_csv(&directory, 1001)).unwrap();
        let first = engine.load_page(0).unwrap();
        assert_eq!(first.height(), PAGE_SIZE);
        assert_eq!(first.cell_by_name(0, "id"), Some("0"));
        assert!(Arc::ptr_eq(&first, &engine.load_page(0).unwrap()));
        assert_eq!(engine.load_page(1).unwrap().cell(0, 0), Some("500"));
        assert_eq!(engine.load_page(2).unwrap().height(), 1);
        assert!(engine.load_page(3).is_err());
        assert_eq!(exact_count_calls(), 0);
    }

    #[test]
    fn sorted_pages_keep_the_order() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(large_csv(&directory, 1001)).unwrap();
        engine.add_step(TransformStep::sort("id", true)).unwrap();
        assert_eq!(engine.load_page(0).unwrap().cell(0, 0), Some("1000"));
        assert_eq!(engine.load_page(1).unwrap().cell(0, 0), Some("500"));
    }

    #[test]
    fn profiles_columns() {
        let directory = TempDir::new().unwrap();
        let engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        let profile = engine.profile("score").unwrap();
        assert_eq!(profile.rows, 5);
        assert_eq!(profile.null_count, 1);
        assert_eq!(profile.distinct, 5);
        assert_eq!(profile.min.as_deref(), Some("10"));
        assert_eq!(profile.max.as_deref(), Some("40"));
        assert_eq!(profile.mean, Some(25.0));
        assert_eq!(engine.profile("name").unwrap().mean, None);
        assert_eq!(engine.profile_all().unwrap().len(), 3);
    }

    #[test]
    fn exports_csv_and_parquet() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        engine
            .add_step(TransformStep::filter("dept", FilterOp::Eq, "eng"))
            .unwrap();
        for name in ["out.csv", "out.parquet"] {
            let output = directory.path().join(name);
            let report = if name.ends_with("csv") {
                engine.export_csv(&output).unwrap()
            } else {
                engine.export_parquet(&output).unwrap()
            };
            assert_eq!(report.rows, 2);
            let reopened = DatasetEngine::open(&output).unwrap();
            assert_eq!(reopened.exact_row_count().unwrap(), 2);
            assert_eq!(reopened.column_names(), vec!["name", "score", "dept"]);
        }
    }

    #[test]
    fn scripts_contain_sql_and_python() {
        let directory = TempDir::new().unwrap();
        let mut engine = DatasetEngine::open(sample_csv(&directory)).unwrap();
        engine
            .add_step(TransformStep::filter("score", FilterOp::Gt, "20"))
            .unwrap();
        let scripts = engine.to_scripts().unwrap();
        assert!(scripts.contains("-- DuckDB SQL"));
        assert!(scripts.contains("import duckdb"));
        assert!(scripts.contains("read_csv("));
    }
}
