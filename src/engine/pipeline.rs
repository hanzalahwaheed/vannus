//! Declarative transform steps, lazy compilation, and Python generation.
//!
//! A [`TransformStep`] is pure data: it can be serialized, shown in a UI, and
//! compiled to a lazy Polars plan. Nothing in this module depends on GPUI.

use std::path::Path;

use chrono::NaiveDate;
use polars::prelude::*;
use serde::{Deserialize, Serialize};

use crate::engine::{EngineError, EngineResult, SourceFormat};
use crate::state::history::HasEnabled;

/// Comparison operators for a [`TransformStep::Filter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOp {
    /// Equal to the value.
    Eq,
    /// Not equal to the value.
    NotEq,
    /// Greater than the value.
    Gt,
    /// Greater than or equal to the value.
    Gte,
    /// Less than the value.
    Lt,
    /// Less than or equal to the value.
    Lte,
    /// Literal substring match.
    Contains,
    /// The value is null.
    IsNull,
    /// The value is not null.
    IsNotNull,
}

impl FilterOp {
    /// Return `true` when the operator needs a comparison value.
    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }
}

/// The small set of data types a user can cast to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimpleDType {
    /// UTF-8 text.
    String,
    /// Signed 64-bit integer.
    Int64,
    /// 64-bit floating point.
    Float64,
    /// Boolean.
    Boolean,
    /// Calendar date.
    Date,
}

impl SimpleDType {
    /// The equivalent Polars data type.
    pub fn to_dtype(self) -> DataType {
        match self {
            Self::String => DataType::String,
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Boolean => DataType::Boolean,
            Self::Date => DataType::Date,
        }
    }

    /// The equivalent Python Polars type expression.
    pub fn to_python(self) -> &'static str {
        match self {
            Self::String => "pl.String",
            Self::Int64 => "pl.Int64",
            Self::Float64 => "pl.Float64",
            Self::Boolean => "pl.Boolean",
            Self::Date => "pl.Date",
        }
    }
}

/// How [`TransformStep::FillNull`] replaces null values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillStrategy {
    /// Replace nulls with a literal value entered as text.
    Literal(String),
    /// Copy the previous non-null value.
    Forward,
    /// Copy the next non-null value.
    Backward,
    /// Replace nulls with the column mean.
    Mean,
    /// Replace nulls with zero.
    Zero,
}

/// An aggregate used by [`TransformStep::GroupBy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AggFunc {
    /// Count non-null values.
    Count,
    /// Sum.
    Sum,
    /// Mean.
    Mean,
    /// Minimum.
    Min,
    /// Maximum.
    Max,
}

impl AggFunc {
    /// Suffix used in the generated output column name.
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Mean => "mean",
            Self::Min => "min",
            Self::Max => "max",
        }
    }

    /// The Polars Python method name.
    pub fn python_method(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Mean => "mean",
            Self::Min => "min",
            Self::Max => "max",
        }
    }
}

/// Output name for an aggregate: `<column>_<suffix>`.
pub fn aggregate_output_name(column: &str, func: AggFunc) -> String {
    format!("{column}_{}", func.suffix())
}

/// A single declarative data transformation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TransformStep {
    /// Keep rows that match a predicate.
    Filter {
        /// Input column.
        col: String,
        /// Comparison operator.
        op: FilterOp,
        /// Comparison value entered as text.
        value: String,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Sort rows by one column.
    Sort {
        /// Sort column.
        col: String,
        /// Sort descending when true.
        descending: bool,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Remove one column.
    DropColumn {
        /// Column to remove.
        col: String,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Rename one column.
    RenameColumn {
        /// Existing name.
        from: String,
        /// New name.
        to: String,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Cast one column to another type.
    CastColumn {
        /// Column to cast.
        col: String,
        /// Target type.
        target: SimpleDType,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Remove duplicate rows.
    DropDuplicates {
        /// Columns to compare. `None` or an empty list means all columns.
        subset: Option<Vec<String>>,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Replace nulls in one column.
    FillNull {
        /// Column to fill.
        col: String,
        /// Fill strategy.
        strategy: FillStrategy,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
    /// Group rows and aggregate columns.
    GroupBy {
        /// Grouping columns.
        keys: Vec<String>,
        /// `(column, aggregate)` pairs.
        aggs: Vec<(String, AggFunc)>,
        /// Disabled steps stay in history but are not compiled.
        enabled: bool,
    },
}

impl TransformStep {
    /// Construct an enabled filter step.
    pub fn filter(col: impl Into<String>, op: FilterOp, value: impl Into<String>) -> Self {
        Self::Filter {
            col: col.into(),
            op,
            value: value.into(),
            enabled: true,
        }
    }

    /// Construct an enabled sort step.
    pub fn sort(col: impl Into<String>, descending: bool) -> Self {
        Self::Sort {
            col: col.into(),
            descending,
            enabled: true,
        }
    }

    /// Construct an enabled drop-column step.
    pub fn drop_column(col: impl Into<String>) -> Self {
        Self::DropColumn {
            col: col.into(),
            enabled: true,
        }
    }

    /// Construct an enabled rename step.
    pub fn rename_column(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self::RenameColumn {
            from: from.into(),
            to: to.into(),
            enabled: true,
        }
    }

    /// Construct an enabled cast step.
    pub fn cast_column(col: impl Into<String>, target: SimpleDType) -> Self {
        Self::CastColumn {
            col: col.into(),
            target,
            enabled: true,
        }
    }

    /// Construct an enabled drop-duplicates step.
    pub fn drop_duplicates(subset: Option<Vec<String>>) -> Self {
        Self::DropDuplicates {
            subset,
            enabled: true,
        }
    }

    /// Construct an enabled fill-null step.
    pub fn fill_null(col: impl Into<String>, strategy: FillStrategy) -> Self {
        Self::FillNull {
            col: col.into(),
            strategy,
            enabled: true,
        }
    }

    /// Construct an enabled group-by step.
    pub fn group_by(keys: Vec<String>, aggs: Vec<(String, AggFunc)>) -> Self {
        Self::GroupBy {
            keys,
            aggs,
            enabled: true,
        }
    }

    /// Return a copy with the enabled flag set.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.set_enabled(enabled);
        self
    }

    /// Return `true` when this step takes part in compilation.
    pub fn is_enabled(&self) -> bool {
        match self {
            Self::Filter { enabled, .. }
            | Self::Sort { enabled, .. }
            | Self::DropColumn { enabled, .. }
            | Self::RenameColumn { enabled, .. }
            | Self::CastColumn { enabled, .. }
            | Self::DropDuplicates { enabled, .. }
            | Self::FillNull { enabled, .. }
            | Self::GroupBy { enabled, .. } => *enabled,
        }
    }

    /// Set the enabled flag.
    pub fn set_enabled(&mut self, enabled: bool) {
        match self {
            Self::Filter { enabled: flag, .. }
            | Self::Sort { enabled: flag, .. }
            | Self::DropColumn { enabled: flag, .. }
            | Self::RenameColumn { enabled: flag, .. }
            | Self::CastColumn { enabled: flag, .. }
            | Self::DropDuplicates { enabled: flag, .. }
            | Self::FillNull { enabled: flag, .. }
            | Self::GroupBy { enabled: flag, .. } => *flag = enabled,
        }
    }

    /// Validate the step without touching a data source.
    pub fn validate(&self) -> EngineResult<()> {
        match self {
            Self::Filter { col, .. } => require_column(col),
            Self::Sort { col, .. } => require_column(col),
            Self::DropColumn { col, .. } => require_column(col),
            Self::RenameColumn { from, to, .. } => {
                require_column(from)?;
                require_column(to)?;
                if from == to {
                    return Err(EngineError::InvalidStep(
                        "rename source and target are equal".to_string(),
                    ));
                }
                Ok(())
            }
            Self::CastColumn { col, .. } => require_column(col),
            Self::DropDuplicates { subset, .. } => {
                if let Some(columns) = subset {
                    for column in columns {
                        require_column(column)?;
                    }
                }
                Ok(())
            }
            Self::FillNull { col, .. } => require_column(col),
            Self::GroupBy { keys, aggs, .. } => {
                if keys.is_empty() {
                    return Err(EngineError::InvalidStep(
                        "group by needs at least one key column".to_string(),
                    ));
                }
                for key in keys {
                    require_column(key)?;
                }
                if aggs.is_empty() {
                    return Err(EngineError::InvalidStep(
                        "group by needs at least one aggregation".to_string(),
                    ));
                }
                for (column, _) in aggs {
                    require_column(column)?;
                }
                Ok(())
            }
        }
    }

    /// Apply this step to a lazy frame.
    ///
    /// The frame schema is inspected first so that filter and fill values can
    /// be parsed to the column type even when the user typed them as text.
    pub fn apply(&self, frame: LazyFrame) -> EngineResult<LazyFrame> {
        let mut probe = frame.clone();
        let schema = probe.collect_schema()?;
        self.apply_with_schema(frame, &schema)
    }

    /// Apply this step using an already collected schema.
    pub fn apply_with_schema(&self, frame: LazyFrame, schema: &Schema) -> EngineResult<LazyFrame> {
        self.validate()?;
        Ok(match self {
            Self::Filter {
                col: column,
                op,
                value,
                ..
            } => {
                let dtype = column_dtype(schema, column)?;
                let column = col(column.as_str());
                let predicate = match op {
                    FilterOp::IsNull => column.is_null(),
                    FilterOp::IsNotNull => column.is_not_null(),
                    FilterOp::Contains => {
                        if dtype != &DataType::String {
                            return Err(EngineError::InvalidStep(format!(
                                "contains needs a string column, but '{column}' is {dtype}"
                            )));
                        }
                        column.str().contains_literal(lit(value.as_str()))
                    }
                    FilterOp::Eq => column.eq(literal_expr(value, dtype)?),
                    FilterOp::NotEq => column.neq(literal_expr(value, dtype)?),
                    FilterOp::Gt => column.gt(literal_expr(value, dtype)?),
                    FilterOp::Gte => column.gt_eq(literal_expr(value, dtype)?),
                    FilterOp::Lt => column.lt(literal_expr(value, dtype)?),
                    FilterOp::Lte => column.lt_eq(literal_expr(value, dtype)?),
                };
                frame.filter(predicate)
            }
            Self::Sort {
                col: column,
                descending,
                ..
            } => {
                column_dtype(schema, column)?;
                frame.sort_by_exprs(
                    [col(column.as_str())],
                    SortMultipleOptions::default()
                        .with_order_descending(*descending)
                        .with_nulls_last(true),
                )
            }
            Self::DropColumn { col: column, .. } => {
                column_dtype(schema, column)?;
                frame.drop(cols([column.as_str()]))
            }
            Self::RenameColumn { from, to, .. } => {
                column_dtype(schema, from)?;
                if schema.get(to.as_str()).is_some() {
                    return Err(EngineError::InvalidStep(format!(
                        "column '{to}' already exists"
                    )));
                }
                frame.rename([from.as_str()], [to.as_str()], true)
            }
            Self::CastColumn {
                col: column,
                target,
                ..
            } => {
                column_dtype(schema, column)?;
                frame.with_columns([col(column.as_str())
                    .cast(target.to_dtype())
                    .alias(column.as_str())])
            }
            Self::DropDuplicates { subset, .. } => {
                let subset = normalized_subset(subset);
                if let Some(columns) = &subset {
                    for column in columns {
                        column_dtype(schema, column)?;
                    }
                }
                let selector = subset
                    .as_ref()
                    .map(|columns| cols(columns.iter().map(String::as_str)));
                frame.unique_stable(selector, UniqueKeepStrategy::First)
            }
            Self::FillNull {
                col: column,
                strategy,
                ..
            } => {
                let dtype = column_dtype(schema, column)?;
                let column_expr = col(column.as_str());
                let filled = match strategy {
                    FillStrategy::Literal(value) => {
                        column_expr.fill_null(literal_expr(value, dtype)?)
                    }
                    FillStrategy::Forward => {
                        column_expr.fill_null_with_strategy(FillNullStrategy::Forward(None))
                    }
                    FillStrategy::Backward => {
                        column_expr.fill_null_with_strategy(FillNullStrategy::Backward(None))
                    }
                    FillStrategy::Mean => {
                        if !dtype.is_numeric() {
                            return Err(EngineError::InvalidStep(format!(
                                "mean fill needs a numeric column, but '{column}' is {dtype}"
                            )));
                        }
                        let float_column = column_expr.cast(DataType::Float64);
                        float_column.clone().fill_null(float_column.mean())
                    }
                    FillStrategy::Zero => zero_fill(column_expr, dtype),
                };
                frame.with_columns([filled.alias(column.as_str())])
            }
            Self::GroupBy { keys, aggs, .. } => {
                for key in keys {
                    column_dtype(schema, key)?;
                }
                let keys = keys.iter().map(|key| col(key.as_str())).collect::<Vec<_>>();
                let aggs = aggs
                    .iter()
                    .map(|(column, func)| {
                        column_dtype(schema, column)?;
                        Ok(aggregate_expr(column, *func))
                    })
                    .collect::<EngineResult<Vec<_>>>()?;
                frame.group_by_stable(keys).agg(aggs)
            }
        })
    }

    /// Render this step as a Python Polars method call without the leading dot.
    pub fn to_python(&self) -> String {
        match self {
            Self::Filter {
                col: column,
                op,
                value,
                ..
            } => {
                let column = python_column(column);
                let predicate = match op {
                    FilterOp::Eq => format!("{column} == {}", python_scalar(value)),
                    FilterOp::NotEq => format!("{column} != {}", python_scalar(value)),
                    FilterOp::Gt => format!("{column} > {}", python_scalar(value)),
                    FilterOp::Gte => format!("{column} >= {}", python_scalar(value)),
                    FilterOp::Lt => format!("{column} < {}", python_scalar(value)),
                    FilterOp::Lte => format!("{column} <= {}", python_scalar(value)),
                    FilterOp::Contains => format!(
                        "{column}.str.contains({}, literal=True)",
                        python_string(value)
                    ),
                    FilterOp::IsNull => format!("{column}.is_null()"),
                    FilterOp::IsNotNull => format!("{column}.is_not_null()"),
                };
                format!("filter({predicate})")
            }
            Self::Sort {
                col: column,
                descending,
                ..
            } => format!(
                "sort({}, descending={}, nulls_last=True)",
                python_string(column),
                python_bool(*descending)
            ),
            Self::DropColumn { col: column, .. } => format!("drop({})", python_string(column)),
            Self::RenameColumn { from, to, .. } => {
                format!("rename({{{}: {}}})", python_string(from), python_string(to))
            }
            Self::CastColumn {
                col: column,
                target,
                ..
            } => format!(
                "with_columns(pl.col({}).cast({}))",
                python_string(column),
                target.to_python()
            ),
            Self::DropDuplicates { subset, .. } => {
                let subset = normalized_subset(subset);
                match subset {
                    Some(columns) => format!(
                        "unique(subset=[{}], keep=\"first\", maintain_order=True)",
                        python_list(&columns)
                    ),
                    None => "unique(keep=\"first\", maintain_order=True)".to_string(),
                }
            }
            Self::FillNull {
                col: column,
                strategy,
                ..
            } => {
                let column = python_column(column);
                let filled = match strategy {
                    FillStrategy::Literal(value) => {
                        format!("{column}.fill_null({})", python_scalar(value))
                    }
                    FillStrategy::Forward => {
                        format!("{column}.fill_null(strategy=\"forward\")")
                    }
                    FillStrategy::Backward => {
                        format!("{column}.fill_null(strategy=\"backward\")")
                    }
                    FillStrategy::Mean => {
                        format!(
                            "{column}.cast(pl.Float64).fill_null({column}.cast(pl.Float64).mean())"
                        )
                    }
                    FillStrategy::Zero => format!("{column}.fill_null(0)"),
                };
                format!("with_columns({filled})")
            }
            Self::GroupBy { keys, aggs, .. } => {
                let keys = python_list(keys);
                let aggs = aggs
                    .iter()
                    .map(|(column, func)| {
                        format!(
                            "pl.col({}).{}().alias({})",
                            python_string(column),
                            func.python_method(),
                            python_string(&aggregate_output_name(column, *func))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("group_by([{keys}], maintain_order=True).agg([{aggs}])")
            }
        }
    }
}

impl HasEnabled for TransformStep {
    fn is_enabled(&self) -> bool {
        TransformStep::is_enabled(self)
    }

    fn set_enabled(&mut self, enabled: bool) {
        TransformStep::set_enabled(self, enabled);
    }
}

fn require_column(column: &str) -> EngineResult<()> {
    if column.trim().is_empty() {
        return Err(EngineError::InvalidStep(
            "column name must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn column_dtype<'a>(schema: &'a Schema, column: &str) -> EngineResult<&'a DataType> {
    schema
        .get(column)
        .ok_or_else(|| EngineError::InvalidStep(format!("unknown column '{column}'")))
}

fn normalized_subset(subset: &Option<Vec<String>>) -> Option<Vec<String>> {
    subset
        .as_ref()
        .filter(|columns| !columns.is_empty())
        .cloned()
}

fn aggregate_expr(column: &str, func: AggFunc) -> Expr {
    let expr = col(column);
    let expr = match func {
        AggFunc::Count => expr.count(),
        AggFunc::Sum => expr.sum(),
        AggFunc::Mean => expr.mean(),
        AggFunc::Min => expr.min(),
        AggFunc::Max => expr.max(),
    };
    expr.alias(aggregate_output_name(column, func))
}

fn zero_fill(column: Expr, dtype: &DataType) -> Expr {
    if dtype.is_numeric() {
        column.fill_null_with_strategy(FillNullStrategy::Zero)
    } else if dtype == &DataType::String {
        column.fill_null(lit("0"))
    } else if dtype == &DataType::Boolean {
        column.fill_null(lit(false))
    } else {
        column.fill_null(lit(0i64).cast(dtype.clone()))
    }
}

/// Build a literal expression from text, using the target column type.
pub fn literal_expr(value: &str, dtype: &DataType) -> EngineResult<Expr> {
    match dtype {
        DataType::Boolean => {
            let parsed = match value.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                other => {
                    return Err(EngineError::InvalidStep(format!(
                        "cannot parse '{other}' as a boolean"
                    )));
                }
            };
            Ok(lit(parsed))
        }
        DataType::String => Ok(lit(value.to_string())),
        DataType::Date => {
            let date = NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").map_err(|_| {
                EngineError::InvalidStep(format!(
                    "cannot parse '{value}' as a date (expected YYYY-MM-DD)"
                ))
            })?;
            Ok(lit(date))
        }
        dtype if dtype.is_float() => {
            let parsed: f64 = value.trim().parse().map_err(|_| {
                EngineError::InvalidStep(format!("cannot parse '{value}' as a number"))
            })?;
            Ok(lit(parsed).cast(dtype.clone()))
        }
        dtype if dtype.is_integer() => {
            if dtype.is_unsigned_integer() {
                let parsed: u64 = value.trim().parse().map_err(|_| {
                    EngineError::InvalidStep(format!(
                        "cannot parse '{value}' as a non-negative integer"
                    ))
                })?;
                Ok(lit(parsed).cast(dtype.clone()))
            } else {
                let parsed: i64 = value.trim().parse().map_err(|_| {
                    EngineError::InvalidStep(format!("cannot parse '{value}' as an integer"))
                })?;
                Ok(lit(parsed).cast(dtype.clone()))
            }
        }
        dtype => Ok(lit(value.to_string()).cast(dtype.clone())),
    }
}

/// Compile every enabled step on top of `base`.
pub fn compile_steps(base: LazyFrame, steps: &[TransformStep]) -> EngineResult<LazyFrame> {
    let mut frame = base;
    for step in steps.iter().filter(|step| step.is_enabled()) {
        frame = step.apply(frame)?;
    }
    Ok(frame)
}

/// Compile every enabled step, keeping disabled steps in the list.
pub fn compile_all(base: LazyFrame, steps: &[TransformStep]) -> EngineResult<LazyFrame> {
    compile_steps(base, steps)
}

/// A named transform pipeline.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    steps: Vec<TransformStep>,
}

impl Pipeline {
    /// Create an empty pipeline.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a pipeline from a list of steps.
    pub fn from_steps(steps: Vec<TransformStep>) -> Self {
        Self { steps }
    }

    /// All steps, including disabled steps.
    pub fn steps(&self) -> &[TransformStep] {
        &self.steps
    }

    /// Number of steps, including disabled steps.
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// Return `true` when the pipeline has no steps.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Mutable access to all steps.
    pub fn steps_mut(&mut self) -> &mut Vec<TransformStep> {
        &mut self.steps
    }

    /// Append a step.
    pub fn push(&mut self, step: TransformStep) {
        self.steps.push(step);
    }

    /// Remove a step by index.
    pub fn remove(&mut self, index: usize) -> Option<TransformStep> {
        (index < self.steps.len()).then(|| self.steps.remove(index))
    }

    /// Toggle a step by index.
    pub fn toggle(&mut self, index: usize) -> bool {
        let Some(step) = self.steps.get_mut(index) else {
            return false;
        };
        let enabled = step.is_enabled();
        step.set_enabled(!enabled);
        true
    }

    /// Move a step from one index to another.
    pub fn move_step(&mut self, from: usize, to: usize) -> bool {
        if from >= self.steps.len() || to >= self.steps.len() || from == to {
            return false;
        }
        let step = self.steps.remove(from);
        self.steps.insert(to, step);
        true
    }

    /// References to the enabled steps in application order.
    pub fn enabled_steps(&self) -> Vec<&TransformStep> {
        self.steps.iter().filter(|step| step.is_enabled()).collect()
    }

    /// Compile the enabled steps on top of `base`.
    pub fn compile(&self, base: LazyFrame) -> EngineResult<LazyFrame> {
        compile_steps(base, &self.steps)
    }

    /// Generate a standalone Python script for this pipeline.
    pub fn to_python(&self, source: &Path) -> EngineResult<String> {
        let format = SourceFormat::from_path(source)?;
        Ok(self.to_python_for_format(source, format))
    }

    /// Generate a standalone Python script for a known source format.
    pub fn to_python_for_format(&self, source: &Path, format: SourceFormat) -> String {
        self.to_python_with_expr(&scan_expression(source, format))
    }

    /// Alias for [`Pipeline::to_python`].
    pub fn to_python_polars_code(&self, source: &Path) -> EngineResult<String> {
        self.to_python(source)
    }

    fn to_python_with_expr(&self, source_expr: &str) -> String {
        let steps = self.enabled_steps();
        let mut code = String::from("import polars as pl\n\n");
        if steps.is_empty() {
            code.push_str(&format!("df = {source_expr}.collect()\n"));
            return code;
        }

        code.push_str("df = (\n    ");
        code.push_str(source_expr);
        for step in steps {
            code.push_str("\n    .");
            code.push_str(&step.to_python());
        }
        code.push_str("\n    .collect()\n)\n");
        code
    }
}

/// Python scan expression for a source file.
pub fn scan_expression(source: &Path, format: SourceFormat) -> String {
    let path = python_string(&source.to_string_lossy());
    match format {
        SourceFormat::Csv => format!("pl.scan_csv({path})"),
        SourceFormat::Tsv => format!("pl.scan_csv({path}, separator=\"\\t\")"),
        SourceFormat::Parquet => format!("pl.scan_parquet({path})"),
    }
}

fn python_column(column: &str) -> String {
    format!("pl.col({})", python_string(column))
}

fn python_list(columns: &[String]) -> String {
    columns
        .iter()
        .map(|column| python_string(column))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Render a text value as a Python scalar, inferring numbers and booleans.
pub fn python_scalar(value: &str) -> String {
    let trimmed = value.trim();
    if let Ok(integer) = trimmed.parse::<i64>() {
        return integer.to_string();
    }
    if let Ok(float) = trimmed.parse::<f64>()
        && float.is_finite()
    {
        return float.to_string();
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "true" => "True".to_string(),
        "false" => "False".to_string(),
        _ => python_string(value),
    }
}

fn python_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// Escape a Rust string for a double-quoted Python string literal.
pub fn python_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character => out.push(character),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> DataFrame {
        df!(
            "name" => &[Some("Alice"), Some("Bob"), Some("Cara"), Some("Dan"), None],
            "dept" => &[Some("eng"), Some("eng"), Some("sales"), Some("sales"), Some("eng")],
            "score" => &[Some(10i64), Some(20), Some(30), Some(40), None],
            "active" => &[Some(true), Some(false), Some(true), Some(true), Some(false)],
        )
        .unwrap()
    }

    fn collect_step(step: &TransformStep) -> DataFrame {
        step.apply(sample().lazy()).unwrap().collect().unwrap()
    }

    fn scores(frame: &DataFrame) -> Vec<Option<i64>> {
        frame
            .column("score")
            .unwrap()
            .i64()
            .unwrap()
            .iter()
            .collect()
    }

    #[test]
    fn public_enum_shapes_match_the_specification() {
        let steps = vec![
            TransformStep::Filter {
                col: "score".to_string(),
                op: FilterOp::Gt,
                value: "10".to_string(),
                enabled: true,
            },
            TransformStep::Sort {
                col: "score".to_string(),
                descending: false,
                enabled: true,
            },
            TransformStep::DropColumn {
                col: "name".to_string(),
                enabled: true,
            },
            TransformStep::RenameColumn {
                from: "score".to_string(),
                to: "points".to_string(),
                enabled: true,
            },
            TransformStep::CastColumn {
                col: "points".to_string(),
                target: SimpleDType::Float64,
                enabled: true,
            },
            TransformStep::DropDuplicates {
                subset: Some(vec!["dept".to_string()]),
                enabled: true,
            },
            TransformStep::FillNull {
                col: "points".to_string(),
                strategy: FillStrategy::Zero,
                enabled: true,
            },
            TransformStep::GroupBy {
                keys: vec!["dept".to_string()],
                aggs: vec![("points".to_string(), AggFunc::Mean)],
                enabled: true,
            },
        ];
        assert_eq!(steps.len(), 8);
        assert!(FilterOp::Contains.needs_value());
        assert!(!FilterOp::IsNull.needs_value());
        assert_eq!(SimpleDType::Date.to_python(), "pl.Date");
        assert_eq!(aggregate_output_name("points", AggFunc::Sum), "points_sum");

        let json = serde_json::to_string(&steps).unwrap();
        let decoded: Vec<TransformStep> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, steps);
    }

    #[test]
    fn simple_dtype_maps_every_variant() {
        assert_eq!(SimpleDType::String.to_dtype(), DataType::String);
        assert_eq!(SimpleDType::Int64.to_dtype(), DataType::Int64);
        assert_eq!(SimpleDType::Float64.to_dtype(), DataType::Float64);
        assert_eq!(SimpleDType::Boolean.to_dtype(), DataType::Boolean);
        assert_eq!(SimpleDType::Date.to_dtype(), DataType::Date);

        assert_eq!(SimpleDType::String.to_python(), "pl.String");
        assert_eq!(SimpleDType::Int64.to_python(), "pl.Int64");
        assert_eq!(SimpleDType::Float64.to_python(), "pl.Float64");
        assert_eq!(SimpleDType::Boolean.to_python(), "pl.Boolean");
        assert_eq!(SimpleDType::Date.to_python(), "pl.Date");
    }

    #[test]
    fn fill_strategy_serializes_every_variant() {
        let strategies = vec![
            FillStrategy::Literal("unknown".to_string()),
            FillStrategy::Forward,
            FillStrategy::Backward,
            FillStrategy::Mean,
            FillStrategy::Zero,
        ];
        let json = serde_json::to_string(&strategies).unwrap();
        let decoded: Vec<FillStrategy> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, strategies);

        let step = TransformStep::fill_null("name", FillStrategy::Literal("x".to_string()));
        let json = serde_json::to_string(&step).unwrap();
        let decoded: TransformStep = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, step);
    }

    #[test]
    fn filter_numeric_operators_parse_text_values() {
        let cases = [
            (FilterOp::Eq, "20", vec![Some(20)]),
            (FilterOp::NotEq, "20", vec![Some(10), Some(30), Some(40)]),
            (FilterOp::Gt, "20", vec![Some(30), Some(40)]),
            (FilterOp::Gte, "20", vec![Some(20), Some(30), Some(40)]),
            (FilterOp::Lt, "30", vec![Some(10), Some(20)]),
            (FilterOp::Lte, "30", vec![Some(10), Some(20), Some(30)]),
        ];
        for (op, value, expected) in cases {
            let step = TransformStep::filter("score", op, value);
            assert_eq!(scores(&collect_step(&step)), expected, "{op:?}");
        }
    }

    #[test]
    fn filter_string_boolean_and_null_operators() {
        let contains = TransformStep::filter("name", FilterOp::Contains, "a");
        let frame = collect_step(&contains);
        assert_eq!(frame.height(), 2);
        assert_eq!(
            frame
                .column("name")
                .unwrap()
                .str()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some("Cara"), Some("Dan")]
        );

        let literal = TransformStep::filter("name", FilterOp::Contains, ".");
        assert_eq!(collect_step(&literal).height(), 0);

        let bools = TransformStep::filter("active", FilterOp::Eq, "true");
        assert_eq!(collect_step(&bools).height(), 3);

        let nulls = collect_step(&TransformStep::filter("name", FilterOp::IsNull, ""));
        assert_eq!(nulls.height(), 1);
        let not_nulls = collect_step(&TransformStep::filter("name", FilterOp::IsNotNull, ""));
        assert_eq!(not_nulls.height(), 4);
    }

    #[test]
    fn filter_rejects_bad_values_and_unknown_columns() {
        let bad_number = TransformStep::filter("score", FilterOp::Gt, "many");
        assert!(bad_number.apply(sample().lazy()).is_err());

        let bad_contains = TransformStep::filter("score", FilterOp::Contains, "1");
        assert!(bad_contains.apply(sample().lazy()).is_err());

        let missing = TransformStep::filter("missing", FilterOp::Eq, "1");
        assert!(missing.apply(sample().lazy()).is_err());
    }

    #[test]
    fn sort_ascending_and_descending() {
        let frame = collect_step(&TransformStep::sort("score", true));
        assert_eq!(
            scores(&frame),
            vec![Some(40), Some(30), Some(20), Some(10), None]
        );

        let frame = collect_step(&TransformStep::sort("score", false));
        assert_eq!(
            scores(&frame),
            vec![Some(10), Some(20), Some(30), Some(40), None]
        );
    }

    #[test]
    fn drop_and_rename_columns() {
        let dropped = collect_step(&TransformStep::drop_column("active"));
        assert_eq!(dropped.get_column_names(), vec!["name", "dept", "score"]);

        let renamed = collect_step(&TransformStep::rename_column("score", "points"));
        assert_eq!(
            renamed.get_column_names(),
            vec!["name", "dept", "points", "active"]
        );

        let conflict = TransformStep::rename_column("score", "name");
        assert!(conflict.apply(sample().lazy()).is_err());
    }

    #[test]
    fn cast_column_changes_dtype() {
        let frame = collect_step(&TransformStep::cast_column("score", SimpleDType::Float64));
        assert_eq!(frame.column("score").unwrap().dtype(), &DataType::Float64);
        assert_eq!(
            frame
                .column("score")
                .unwrap()
                .f64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(10.0), Some(20.0), Some(30.0), Some(40.0), None]
        );
    }

    #[test]
    fn cast_string_column_to_date() {
        let frame = df!("day" => &["2024-01-01", "2024-02-01"]).unwrap().lazy();
        let frame = TransformStep::cast_column("day", SimpleDType::Date)
            .apply(frame)
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(frame.column("day").unwrap().dtype(), &DataType::Date);
    }

    #[test]
    fn drop_duplicates_uses_subset_or_all_columns() {
        let frame = df!(
            "group" => &["a", "a", "b", "b", "b"],
            "value" => &[1i64, 2, 3, 4, 5],
        )
        .unwrap()
        .lazy();

        let subset = TransformStep::drop_duplicates(Some(vec!["group".to_string()]))
            .apply(frame.clone())
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(subset.height(), 2);
        assert_eq!(
            subset
                .column("value")
                .unwrap()
                .i64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(1), Some(3)]
        );

        let all = TransformStep::drop_duplicates(None)
            .apply(frame.clone())
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(all.height(), 5);

        let empty = TransformStep::drop_duplicates(Some(Vec::new()))
            .apply(frame)
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(empty.height(), 5);
    }

    #[test]
    fn every_fill_strategy_works() {
        let literal = collect_step(&TransformStep::fill_null(
            "score",
            FillStrategy::Literal("0".to_string()),
        ));
        assert_eq!(
            scores(&literal),
            vec![Some(10), Some(20), Some(30), Some(40), Some(0)]
        );

        let zero = collect_step(&TransformStep::fill_null("score", FillStrategy::Zero));
        assert_eq!(
            scores(&zero),
            vec![Some(10), Some(20), Some(30), Some(40), Some(0)]
        );

        let mean = collect_step(&TransformStep::fill_null("score", FillStrategy::Mean));
        assert_eq!(
            mean.column("score")
                .unwrap()
                .f64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(10.0), Some(20.0), Some(30.0), Some(40.0), Some(25.0)]
        );

        let frame = df!("value" => &[Some(1i64), None, None, Some(4)])
            .unwrap()
            .lazy();
        let forward = TransformStep::fill_null("value", FillStrategy::Forward)
            .apply(frame.clone())
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(
            forward
                .column("value")
                .unwrap()
                .i64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(1), Some(1), Some(1), Some(4)]
        );

        let backward = TransformStep::fill_null("value", FillStrategy::Backward)
            .apply(frame)
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(
            backward
                .column("value")
                .unwrap()
                .i64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(1), Some(4), Some(4), Some(4)]
        );
    }

    #[test]
    fn literal_fill_parses_strings_for_text_and_booleans() {
        let names = collect_step(&TransformStep::fill_null(
            "name",
            FillStrategy::Literal("unknown".to_string()),
        ));
        assert_eq!(
            names
                .column("name")
                .unwrap()
                .str()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![
                Some("Alice"),
                Some("Bob"),
                Some("Cara"),
                Some("Dan"),
                Some("unknown")
            ]
        );

        let frame = df!("flag" => &[Some(true), None]).unwrap().lazy();
        let flags = TransformStep::fill_null("flag", FillStrategy::Literal("false".to_string()))
            .apply(frame)
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(
            flags
                .column("flag")
                .unwrap()
                .bool()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(true), Some(false)]
        );
    }

    #[test]
    fn mean_fill_rejects_text_columns() {
        let step = TransformStep::fill_null("name", FillStrategy::Mean);
        assert!(step.apply(sample().lazy()).is_err());
    }

    #[test]
    fn group_by_output_names_are_stable() {
        let step = TransformStep::group_by(
            vec!["dept".to_string()],
            vec![
                ("score".to_string(), AggFunc::Sum),
                ("score".to_string(), AggFunc::Mean),
                ("score".to_string(), AggFunc::Count),
                ("score".to_string(), AggFunc::Min),
                ("score".to_string(), AggFunc::Max),
            ],
        );
        let frame = collect_step(&step)
            .sort(["dept"], SortMultipleOptions::default())
            .unwrap();
        assert_eq!(frame.height(), 2);
        assert_eq!(
            frame.get_column_names(),
            vec![
                "dept",
                "score_sum",
                "score_mean",
                "score_count",
                "score_min",
                "score_max"
            ]
        );
        assert_eq!(
            frame
                .column("score_sum")
                .unwrap()
                .i64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(30), Some(70)]
        );
        assert_eq!(
            frame
                .column("score_mean")
                .unwrap()
                .f64()
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            vec![Some(15.0), Some(35.0)]
        );
    }

    #[test]
    fn disabled_steps_are_not_compiled() {
        let steps = vec![
            TransformStep::filter("score", FilterOp::Gt, "20"),
            TransformStep::drop_column("name").with_enabled(false),
        ];
        let frame = compile_steps(sample().lazy(), &steps)
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(frame.height(), 2);
        assert!(frame.column("name").is_ok());
    }

    #[test]
    fn validation_rejects_bad_steps() {
        assert!(TransformStep::drop_column("  ").validate().is_err());
        assert!(TransformStep::rename_column("a", "a").validate().is_err());
        assert!(
            TransformStep::group_by(Vec::new(), Vec::new())
                .validate()
                .is_err()
        );
        assert!(
            TransformStep::group_by(vec!["a".to_string()], vec![("".to_string(), AggFunc::Sum)])
                .validate()
                .is_err()
        );
    }

    #[test]
    fn pipeline_wrapper_compiles_and_serializes() {
        let pipeline = Pipeline::from_steps(vec![
            TransformStep::filter("score", FilterOp::Gte, "20"),
            TransformStep::sort("score", true).with_enabled(false),
        ]);
        assert_eq!(pipeline.enabled_steps().len(), 1);
        let frame = pipeline
            .compile(sample().lazy())
            .unwrap()
            .collect()
            .unwrap();
        assert_eq!(frame.height(), 3);

        let json = serde_json::to_string(&pipeline).unwrap();
        let decoded: Pipeline = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, pipeline);
    }

    #[test]
    fn python_generation_covers_every_variant_and_collects() {
        let steps = vec![
            TransformStep::filter("score", FilterOp::Gt, "5"),
            TransformStep::filter("name", FilterOp::Contains, "Ali"),
            TransformStep::filter("name", FilterOp::IsNull, ""),
            TransformStep::filter("name", FilterOp::IsNotNull, ""),
            TransformStep::sort("score", true),
            TransformStep::drop_column("active"),
            TransformStep::rename_column("score", "points"),
            TransformStep::cast_column("points", SimpleDType::Float64),
            TransformStep::drop_duplicates(Some(vec!["dept".to_string()])),
            TransformStep::fill_null("points", FillStrategy::Literal("0".to_string())),
            TransformStep::group_by(
                vec!["dept".to_string()],
                vec![("points".to_string(), AggFunc::Mean)],
            ),
        ];
        let code = Pipeline::from_steps(steps)
            .to_python(Path::new("data.csv"))
            .unwrap();
        assert!(code.starts_with("import polars as pl\n\n"));
        assert!(code.contains("pl.scan_csv(\"data.csv\")"));
        assert!(code.contains(".filter(pl.col(\"score\") > 5)"));
        assert!(code.contains(".filter(pl.col(\"name\").str.contains(\"Ali\", literal=True))"));
        assert!(code.contains(".filter(pl.col(\"name\").is_null())"));
        assert!(code.contains(".filter(pl.col(\"name\").is_not_null())"));
        assert!(code.contains(".sort(\"score\", descending=True, nulls_last=True)"));
        assert!(code.contains(".drop(\"active\")"));
        assert!(code.contains(".rename({\"score\": \"points\"})"));
        assert!(code.contains(".with_columns(pl.col(\"points\").cast(pl.Float64))"));
        assert!(code.contains(".unique(subset=[\"dept\"], keep=\"first\", maintain_order=True)"));
        assert!(code.contains(".with_columns(pl.col(\"points\").fill_null(0))"));
        assert!(code.contains(
            ".group_by([\"dept\"], maintain_order=True).agg([pl.col(\"points\").mean().alias(\"points_mean\")])"
        ));
        assert!(code.trim_end().ends_with(')'));
        assert!(code.contains("\n    .collect()\n)"));
    }

    #[test]
    fn python_generation_covers_numeric_filter_operators() {
        for (op, expected) in [
            (FilterOp::Eq, "== 5"),
            (FilterOp::NotEq, "!= 5"),
            (FilterOp::Gt, "> 5"),
            (FilterOp::Gte, ">= 5"),
            (FilterOp::Lt, "< 5"),
            (FilterOp::Lte, "<= 5"),
        ] {
            let pipeline = Pipeline::from_steps(vec![TransformStep::filter("score", op, "5")]);
            let code = pipeline.to_python(Path::new("data.csv")).unwrap();
            assert!(
                code.contains(&format!("pl.col(\"score\") {expected}")),
                "{op:?}: {code}"
            );
        }
    }

    #[test]
    fn python_generation_emits_only_enabled_steps() {
        let pipeline = Pipeline::from_steps(vec![
            TransformStep::filter("score", FilterOp::Gt, "20"),
            TransformStep::sort("score", true).with_enabled(false),
        ]);
        let code = pipeline.to_python(Path::new("data.csv")).unwrap();
        assert!(code.contains(".filter("));
        assert!(!code.contains(".sort("));
        assert!(code.contains(".collect()"));
    }

    #[test]
    fn python_generation_handles_every_fill_strategy() {
        for (strategy, expected) in [
            (FillStrategy::Forward, "fill_null(strategy=\"forward\")"),
            (FillStrategy::Backward, "fill_null(strategy=\"backward\")"),
            (
                FillStrategy::Mean,
                "cast(pl.Float64).fill_null(pl.col(\"score\").cast(pl.Float64).mean())",
            ),
            (FillStrategy::Zero, "fill_null(0)"),
        ] {
            let pipeline = Pipeline::from_steps(vec![TransformStep::fill_null("score", strategy)]);
            let code = pipeline.to_python(Path::new("data.csv")).unwrap();
            assert!(code.contains(expected), "{code}");
        }
    }

    #[test]
    fn python_generation_without_steps_is_a_scan_and_collect() {
        let code = Pipeline::new().to_python(Path::new("x.csv")).unwrap();
        assert_eq!(
            code,
            "import polars as pl\n\ndf = pl.scan_csv(\"x.csv\").collect()\n"
        );
    }

    #[test]
    fn python_generation_uses_tsv_and_parquet_scans() {
        let tsv = Pipeline::new().to_python(Path::new("data.tsv")).unwrap();
        assert!(tsv.contains("pl.scan_csv(\"data.tsv\", separator=\"\\t\")"));

        let parquet = Pipeline::new()
            .to_python(Path::new("data.parquet"))
            .unwrap();
        assert!(parquet.contains("pl.scan_parquet(\"data.parquet\")"));
    }

    #[test]
    fn python_generation_escapes_paths() {
        let code = Pipeline::new().to_python(Path::new("quote\".csv")).unwrap();
        assert!(code.contains("quote\\\""));
    }

    #[test]
    fn python_generation_rejects_unknown_extensions() {
        assert!(Pipeline::new().to_python(Path::new("data.txt")).is_err());
    }
}
