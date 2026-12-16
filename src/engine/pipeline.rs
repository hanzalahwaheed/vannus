//! Declarative transform steps.
//!
//! A [`TransformStep`] is pure data: it can be serialized, shown in a UI, and
//! compiled to DuckDB SQL by [`crate::engine::sql`]. Nothing in this module
//! depends on GPUI.

use serde::{Deserialize, Serialize};

use crate::engine::{EngineError, EngineResult};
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
            Self::Filter { col, .. }
            | Self::Sort { col, .. }
            | Self::DropColumn { col, .. }
            | Self::CastColumn { col, .. }
            | Self::FillNull { col, .. } => require_column(col),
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
            Self::DropDuplicates { subset, .. } => {
                for column in subset.iter().flatten() {
                    require_column(column)?;
                }
                Ok(())
            }
            Self::GroupBy { keys, aggs, .. } => {
                if keys.is_empty() {
                    return Err(EngineError::InvalidStep(
                        "group by needs at least one key column".to_string(),
                    ));
                }
                if aggs.is_empty() {
                    return Err(EngineError::InvalidStep(
                        "group by needs at least one aggregation".to_string(),
                    ));
                }
                for key in keys {
                    require_column(key)?;
                }
                for (column, _) in aggs {
                    require_column(column)?;
                }
                Ok(())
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

/// An ordered list of transform steps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    steps: Vec<TransformStep>,
}

impl Pipeline {
    /// Create a pipeline from a list of steps.
    pub fn from_steps(steps: Vec<TransformStep>) -> Self {
        Self { steps }
    }

    /// All steps, including disabled steps.
    pub fn steps(&self) -> &[TransformStep] {
        &self.steps
    }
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

    #[test]
    fn steps_serialize_and_round_trip() {
        let steps = vec![
            TransformStep::filter("score", FilterOp::Gt, "10"),
            TransformStep::sort("score", false),
            TransformStep::drop_column("name"),
            TransformStep::rename_column("score", "points"),
            TransformStep::cast_column("points", SimpleDType::Float64),
            TransformStep::drop_duplicates(Some(vec!["dept".to_string()])),
            TransformStep::fill_null("points", FillStrategy::Literal("x".to_string())),
            TransformStep::group_by(
                vec!["dept".to_string()],
                vec![("points".to_string(), AggFunc::Mean)],
            ),
        ];
        let json = serde_json::to_string(&steps).unwrap();
        let decoded: Vec<TransformStep> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, steps);
        assert_eq!(aggregate_output_name("points", AggFunc::Sum), "points_sum");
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
        assert!(FilterOp::Contains.needs_value());
        assert!(!FilterOp::IsNull.needs_value());
    }

    #[test]
    fn python_strings_are_escaped() {
        assert_eq!(python_string("a\"b"), "\"a\\\"b\"");
    }
}
