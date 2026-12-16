//! Column profiling with one DuckDB aggregate query per column.

use serde::{Deserialize, Serialize};

use crate::engine::sql::quote_ident;
use crate::engine::{EngineError, EngineResult, table};

/// Summary statistics for one column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnProfile {
    /// Column name.
    pub column: String,
    /// DuckDB data type rendered as text.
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

/// Return `true` for DuckDB numeric type names.
pub fn is_numeric_type(dtype: &str) -> bool {
    const NUMERIC: [&str; 14] = [
        "TINYINT",
        "SMALLINT",
        "INTEGER",
        "BIGINT",
        "HUGEINT",
        "UTINYINT",
        "USMALLINT",
        "UINTEGER",
        "UBIGINT",
        "UHUGEINT",
        "FLOAT",
        "DOUBLE",
        "DECIMAL",
        "REAL",
    ];
    let upper = dtype.to_ascii_uppercase();
    NUMERIC.iter().any(|name| upper.starts_with(name))
}

/// Profile one column of a query.
pub fn profile_column(query: &str, column: &str, dtype: &str) -> EngineResult<ColumnProfile> {
    let c = quote_ident(column);
    let numeric = is_numeric_type(dtype);
    let mean = if numeric {
        format!("avg({c})")
    } else {
        "NULL::DOUBLE".to_string()
    };
    let sql = format!(
        "SELECT count(*), count(*) - count({c}), \
         count(DISTINCT {c}) + CASE WHEN count(*) > count({c}) THEN 1 ELSE 0 END, \
         CAST(min({c}) AS VARCHAR), CAST(max({c}) AS VARCHAR), {mean} FROM ({query})"
    );
    let connection = table::connect()?;
    let (rows, nulls, distinct, min, max, mean) = connection.query_row(&sql, [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<f64>>(5)?,
        ))
    })?;
    let to_usize = |value: i64| {
        usize::try_from(value).map_err(|_| EngineError::Other(format!("bad count {value}")))
    };
    let rows = to_usize(rows)?;
    let null_count = to_usize(nulls)?;
    Ok(ColumnProfile {
        column: column.to_string(),
        dtype: dtype.to_string(),
        rows,
        null_count,
        null_percentage: if rows == 0 {
            0.0
        } else {
            null_count as f64 / rows as f64 * 100.0
        },
        distinct: to_usize(distinct)?,
        min,
        max,
        mean,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str =
        "SELECT * FROM (VALUES ('Alice', 10), ('Bob', 20), (NULL, NULL)) t(name, score)";

    #[test]
    fn profiles_numeric_and_text_columns() {
        let score = profile_column(SAMPLE, "score", "INTEGER").unwrap();
        assert_eq!(score.rows, 3);
        assert_eq!(score.null_count, 1);
        assert_eq!(score.distinct, 3);
        assert_eq!(score.min.as_deref(), Some("10"));
        assert_eq!(score.mean, Some(15.0));

        let name = profile_column(SAMPLE, "name", "VARCHAR").unwrap();
        assert_eq!(name.max.as_deref(), Some("Bob"));
        assert_eq!(name.mean, None);
    }

    #[test]
    fn empty_results_have_zero_percentage() {
        let profile = profile_column("SELECT 1 AS v WHERE false", "v", "INTEGER").unwrap();
        assert_eq!(profile.rows, 0);
        assert_eq!(profile.null_percentage, 0.0);
    }

    #[test]
    fn unknown_columns_fail() {
        assert!(profile_column(SAMPLE, "missing", "VARCHAR").is_err());
    }

    #[test]
    fn numeric_types_are_detected() {
        assert!(is_numeric_type("BIGINT"));
        assert!(is_numeric_type("DECIMAL(18,3)"));
        assert!(!is_numeric_type("VARCHAR"));
        assert!(!is_numeric_type("DATE"));
    }
}
