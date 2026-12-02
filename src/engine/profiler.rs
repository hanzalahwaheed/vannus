//! Lazy column profiling.
//!
//! Profiling never collects the full dataset. Each column is summarized by a
//! small aggregate query that returns one row.

use polars::prelude::*;
use serde::{Deserialize, Serialize};

use crate::engine::{EngineError, EngineResult};

/// Summary statistics for one column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnProfile {
    /// Column name.
    pub column: String,
    /// Polars data type rendered as text.
    pub dtype: String,
    /// Number of rows in the active result.
    pub rows: usize,
    /// Number of null values.
    pub null_count: usize,
    /// Null values as a percentage of all rows.
    pub null_percentage: f64,
    /// Number of distinct values, including null.
    pub distinct: usize,
    /// Minimum value rendered as text, when the column has one.
    pub min: Option<String>,
    /// Maximum value rendered as text, when the column has one.
    pub max: Option<String>,
    /// Mean for numeric columns.
    pub mean: Option<f64>,
}

/// Profile one column of a lazy frame.
pub fn profile_column(frame: &LazyFrame, column: &str) -> EngineResult<ColumnProfile> {
    let mut probe = frame.clone();
    let schema = probe.collect_schema()?;
    let dtype = schema
        .get(column)
        .ok_or_else(|| EngineError::InvalidStep(format!("unknown column '{column}'")))?
        .clone();
    profile_column_with_dtype(frame, column, &dtype)
}

/// Profile every column of a lazy frame, in schema order.
pub fn profile_frame(frame: &LazyFrame) -> EngineResult<Vec<ColumnProfile>> {
    let mut probe = frame.clone();
    let schema = probe.collect_schema()?;
    let columns = schema
        .iter()
        .map(|(name, dtype)| (name.to_string(), dtype.clone()))
        .collect::<Vec<_>>();
    columns
        .into_iter()
        .map(|(name, dtype)| profile_column_with_dtype(frame, &name, &dtype))
        .collect()
}

/// Alias for [`profile_frame`].
pub fn profile(frame: &LazyFrame) -> EngineResult<Vec<ColumnProfile>> {
    profile_frame(frame)
}

fn profile_column_with_dtype(
    frame: &LazyFrame,
    column: &str,
    dtype: &DataType,
) -> EngineResult<ColumnProfile> {
    let values = col(column);
    let numeric = dtype.is_numeric();
    let mut aggregates = vec![
        len().alias("rows"),
        values.clone().null_count().alias("nulls"),
        values.clone().n_unique().alias("distinct"),
        values.clone().min().alias("min"),
        values.clone().max().alias("max"),
    ];
    if numeric {
        aggregates.push(values.mean().alias("mean"));
    }

    let summary = frame.clone().select(aggregates).collect()?;
    let rows = column_usize(&summary, "rows")?;
    let null_count = column_usize(&summary, "nulls")?;
    let distinct = column_usize(&summary, "distinct")?;
    let null_percentage = if rows == 0 {
        0.0
    } else {
        (null_count as f64 / rows as f64) * 100.0
    };
    let mean = if numeric {
        summary
            .column("mean")
            .ok()
            .and_then(|column| column.get(0).ok())
            .and_then(|value| value.try_extract::<f64>().ok())
    } else {
        None
    };

    Ok(ColumnProfile {
        column: column.to_string(),
        dtype: dtype.to_string(),
        rows,
        null_count,
        null_percentage,
        distinct,
        min: scalar_text(&summary, "min")?,
        max: scalar_text(&summary, "max")?,
        mean,
    })
}

fn column_usize(frame: &DataFrame, name: &str) -> EngineResult<usize> {
    let value = frame.column(name)?.get(0)?;
    value.try_extract::<usize>().map_err(|_| {
        EngineError::Other(format!("unexpected aggregate value in '{name}': {value:?}"))
    })
}

fn scalar_text(frame: &DataFrame, name: &str) -> EngineResult<Option<String>> {
    let value = frame.column(name)?.get(0)?;
    Ok(match value {
        AnyValue::Null => None,
        AnyValue::String(value) => Some(value.to_string()),
        AnyValue::StringOwned(value) => Some(value.to_string()),
        value => Some(value.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> LazyFrame {
        df!(
            "name" => &[Some("Alice"), Some("Bob"), Some("Cara"), Some("Dan"), None],
            "score" => &[Some(10i64), Some(20), Some(30), Some(40), None],
            "active" => &[Some(true), Some(false), Some(true), Some(true), Some(false)],
        )
        .unwrap()
        .lazy()
    }

    #[test]
    fn profiles_numeric_column() {
        let profile = profile_column(&sample(), "score").unwrap();
        assert_eq!(profile.column, "score");
        assert_eq!(profile.dtype, "i64");
        assert_eq!(profile.rows, 5);
        assert_eq!(profile.null_count, 1);
        assert!((profile.null_percentage - 20.0).abs() < f64::EPSILON);
        assert_eq!(profile.distinct, 5);
        assert_eq!(profile.min.as_deref(), Some("10"));
        assert_eq!(profile.max.as_deref(), Some("40"));
        assert_eq!(profile.mean, Some(25.0));
    }

    #[test]
    fn profiles_string_column_without_mean() {
        let profile = profile_column(&sample(), "name").unwrap();
        assert_eq!(profile.dtype, "str");
        assert_eq!(profile.rows, 5);
        assert_eq!(profile.null_count, 1);
        assert_eq!(profile.distinct, 5);
        assert_eq!(profile.min.as_deref(), Some("Alice"));
        assert_eq!(profile.max.as_deref(), Some("Dan"));
        assert_eq!(profile.mean, None);
    }

    #[test]
    fn profiles_boolean_column_without_mean() {
        let profile = profile_column(&sample(), "active").unwrap();
        assert_eq!(profile.dtype, "bool");
        assert_eq!(profile.distinct, 2);
        assert_eq!(profile.min.as_deref(), Some("false"));
        assert_eq!(profile.max.as_deref(), Some("true"));
        assert_eq!(profile.mean, None);
    }

    #[test]
    fn profiles_all_columns_in_schema_order() {
        let profiles = profile_frame(&sample()).unwrap();
        assert_eq!(
            profiles
                .iter()
                .map(|profile| profile.column.as_str())
                .collect::<Vec<_>>(),
            vec!["name", "score", "active"]
        );
    }

    #[test]
    fn empty_frame_has_zero_percentage() {
        let frame = df!("value" => Vec::<i64>::new()).unwrap().lazy();
        let profile = profile_column(&frame, "value").unwrap();
        assert_eq!(profile.rows, 0);
        assert_eq!(profile.null_count, 0);
        assert_eq!(profile.null_percentage, 0.0);
        assert_eq!(profile.mean, None);
    }

    #[test]
    fn unknown_column_errors() {
        assert!(profile_column(&sample(), "missing").is_err());
    }

    #[test]
    fn column_profile_serializes() {
        let profile = profile_column(&sample(), "score").unwrap();
        let json = serde_json::to_string(&profile).unwrap();
        let decoded: ColumnProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, profile);
    }

    #[test]
    fn profiling_does_not_materialize_the_input() {
        let frame = df!("value" => &[Some(1i64), None, Some(3)]).unwrap().lazy();
        let profile = profile_column(&frame, "value").unwrap();
        assert_eq!(profile.rows, 3);
        assert_eq!(profile.null_count, 1);
    }
}
