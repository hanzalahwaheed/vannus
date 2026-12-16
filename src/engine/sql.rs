//! DuckDB SQL compilation and script generation for transform steps.
//!
//! Each enabled step wraps the previous query as a subquery, so the plan stays
//! lazy and DuckDB can push filters and projections down to the file scan.

use std::path::Path;

use crate::engine::pipeline::{AggFunc, FillStrategy, FilterOp, SimpleDType, TransformStep};
use crate::engine::{EngineError, EngineResult, SourceFormat};

/// Hidden ordinal column used to keep source order in order-sensitive steps.
const ORDINAL: &str = "__vannus_ord";

/// Hidden column that holds a whole input row as one struct value.
const ROW_KEY: &str = "__vannus_row";

/// Quote an identifier for DuckDB.
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Quote a string literal for DuckDB.
pub fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

impl SimpleDType {
    /// The equivalent DuckDB type name.
    pub fn to_sql(self) -> &'static str {
        match self {
            Self::String => "VARCHAR",
            Self::Int64 => "BIGINT",
            Self::Float64 => "DOUBLE",
            Self::Boolean => "BOOLEAN",
            Self::Date => "DATE",
        }
    }
}

impl AggFunc {
    /// The DuckDB aggregate function name.
    pub fn sql_function(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Mean => "avg",
            Self::Min => "min",
            Self::Max => "max",
        }
    }
}

/// DuckDB table function that scans a source file.
pub fn scan_sql(source: &Path, format: SourceFormat) -> String {
    let path = quote_literal(&source.to_string_lossy());
    match format {
        SourceFormat::Csv => format!("read_csv({path}, header = true)"),
        SourceFormat::Tsv => format!("read_csv({path}, header = true, delim = '\\t')"),
        SourceFormat::Parquet => format!("read_parquet({path})"),
    }
}

/// Wrap `input` (a full SELECT query) with one step.
pub fn step_sql(step: &TransformStep, input: &str) -> EngineResult<String> {
    step.validate()?;
    let from = format!("({input}) AS t");
    Ok(match step {
        TransformStep::Filter { col, op, value, .. } => {
            let column = quote_ident(col);
            let literal = quote_literal(value);
            let predicate = match op {
                FilterOp::Eq => format!("{column} = {literal}"),
                FilterOp::NotEq => format!("{column} <> {literal}"),
                FilterOp::Gt => format!("{column} > {literal}"),
                FilterOp::Gte => format!("{column} >= {literal}"),
                FilterOp::Lt => format!("{column} < {literal}"),
                FilterOp::Lte => format!("{column} <= {literal}"),
                FilterOp::Contains => format!("contains({column}, {literal})"),
                FilterOp::IsNull => format!("{column} IS NULL"),
                FilterOp::IsNotNull => format!("{column} IS NOT NULL"),
            };
            format!("SELECT * FROM {from} WHERE {predicate}")
        }
        TransformStep::Sort {
            col, descending, ..
        } => format!(
            "SELECT * FROM {from} ORDER BY {} {} NULLS LAST",
            quote_ident(col),
            if *descending { "DESC" } else { "ASC" }
        ),
        TransformStep::DropColumn { col, .. } => {
            format!("SELECT * EXCLUDE ({}) FROM {from}", quote_ident(col))
        }
        TransformStep::RenameColumn { from: old, to, .. } => format!(
            "SELECT * RENAME ({} AS {}) FROM {from}",
            quote_ident(old),
            quote_ident(to)
        ),
        TransformStep::CastColumn { col, target, .. } => format!(
            "SELECT * REPLACE (CAST({c} AS {ty}) AS {c}) FROM {from}",
            c = quote_ident(col),
            ty = target.to_sql()
        ),
        TransformStep::DropDuplicates { subset, .. } => {
            let ord = quote_ident(ORDINAL);
            let key = quote_ident(ROW_KEY);
            match subset.as_ref().filter(|columns| !columns.is_empty()) {
                Some(columns) => {
                    let partition = columns
                        .iter()
                        .map(|column| quote_ident(column))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "SELECT * EXCLUDE ({ord}) FROM (SELECT *, row_number() OVER () AS {ord} FROM {from}) \
                         QUALIFY row_number() OVER (PARTITION BY {partition} ORDER BY {ord}) = 1 ORDER BY {ord}"
                    )
                }
                None => format!(
                    "SELECT * EXCLUDE ({ord}, {key}) FROM \
                     (SELECT *, row_number() OVER () AS {ord}, t AS {key} FROM {from}) \
                     QUALIFY row_number() OVER (PARTITION BY {key} ORDER BY {ord}) = 1 ORDER BY {ord}"
                ),
            }
        }
        TransformStep::FillNull { col, strategy, .. } => {
            let c = quote_ident(col);
            let ord = quote_ident(ORDINAL);
            let filled = match strategy {
                FillStrategy::Literal(value) => format!("coalesce({c}, {})", quote_literal(value)),
                FillStrategy::Zero => format!("coalesce({c}, 0)"),
                FillStrategy::Mean => {
                    format!("coalesce(CAST({c} AS DOUBLE), avg(CAST({c} AS DOUBLE)) OVER ())")
                }
                FillStrategy::Forward => format!(
                    "coalesce({c}, last_value({c} IGNORE NULLS) OVER (ORDER BY {ord} \
                     ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW))"
                ),
                FillStrategy::Backward => format!(
                    "coalesce({c}, first_value({c} IGNORE NULLS) OVER (ORDER BY {ord} \
                     ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING))"
                ),
            };
            format!(
                "SELECT * EXCLUDE ({ord}) REPLACE ({filled} AS {c}) FROM \
                 (SELECT *, row_number() OVER () AS {ord} FROM {from}) ORDER BY {ord}"
            )
        }
        TransformStep::GroupBy { keys, aggs, .. } => {
            let keys = keys
                .iter()
                .map(|key| quote_ident(key))
                .collect::<Vec<_>>()
                .join(", ");
            let aggs = aggs
                .iter()
                .map(|(column, func)| {
                    format!(
                        "{}({}) AS {}",
                        func.sql_function(),
                        quote_ident(column),
                        quote_ident(&crate::engine::aggregate_output_name(column, *func))
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("SELECT {keys}, {aggs} FROM {from} GROUP BY {keys}")
        }
    })
}

/// Compile the enabled steps on top of a source scan.
pub fn compile_sql(
    source: &Path,
    format: SourceFormat,
    steps: &[TransformStep],
) -> EngineResult<String> {
    let mut query = format!("SELECT * FROM {}", scan_sql(source, format));
    for step in steps.iter().filter(|step| step.is_enabled()) {
        query = step_sql(step, &query)?;
    }
    Ok(query)
}

/// A standalone DuckDB SQL script for the enabled steps.
pub fn to_sql_script(
    source: &Path,
    format: SourceFormat,
    steps: &[TransformStep],
) -> EngineResult<String> {
    Ok(format!("{};\n", compile_sql(source, format, steps)?))
}

/// A standalone Python DuckDB script for the enabled steps.
pub fn to_python_duckdb(
    source: &Path,
    format: SourceFormat,
    steps: &[TransformStep],
) -> EngineResult<String> {
    let query = compile_sql(source, format, steps)?;
    if query.contains("\"\"\"") {
        return Err(EngineError::Other(
            "the query contains a triple quote".to_string(),
        ));
    }
    Ok(format!(
        "import duckdb\n\nquery = r\"\"\"\n{query}\n\"\"\"\n\nrel = duckdb.sql(query)\ndf = rel.df()\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_literals_are_escaped() {
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_literal("it's"), "'it''s'");
    }

    #[test]
    fn scans_use_the_source_format() {
        let csv = scan_sql(Path::new("x.csv"), SourceFormat::Csv);
        assert_eq!(csv, "read_csv('x.csv', header = true)");
        let tsv = scan_sql(Path::new("x.tsv"), SourceFormat::Tsv);
        assert!(tsv.contains("delim = '\\t'"));
        let parquet = scan_sql(Path::new("x.parquet"), SourceFormat::Parquet);
        assert_eq!(parquet, "read_parquet('x.parquet')");
    }

    #[test]
    fn disabled_steps_are_skipped() {
        let steps = vec![
            TransformStep::filter("score", FilterOp::Gt, "20"),
            TransformStep::sort("score", true).with_enabled(false),
        ];
        let sql = compile_sql(Path::new("x.csv"), SourceFormat::Csv, &steps).unwrap();
        assert!(sql.contains("WHERE \"score\" > '20'"));
        assert!(!sql.contains("ORDER BY \"score\""));
    }

    #[test]
    fn group_by_uses_generated_output_names() {
        let step = TransformStep::group_by(
            vec!["dept".to_string()],
            vec![("score".to_string(), AggFunc::Mean)],
        );
        let sql = step_sql(&step, "SELECT 1").unwrap();
        assert!(sql.contains("avg(\"score\") AS \"score_mean\""));
        assert!(sql.ends_with("GROUP BY \"dept\""));
    }

    #[test]
    fn every_step_runs_in_duckdb() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("people.csv");
        std::fs::write(
            &path,
            "name,score,dept\nAlice,10,eng\nBob,20,eng\nCara,30,sales\nDan,40,sales\nEve,,\n",
        )
        .unwrap();
        let connection = duckdb::Connection::open_in_memory().unwrap();
        let count = |steps: &[TransformStep]| -> i64 {
            let sql = compile_sql(&path, SourceFormat::Csv, steps).unwrap();
            match connection.query_row(&format!("SELECT count(*) FROM ({sql})"), [], |row| {
                row.get(0)
            }) {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("QUERY FAILED: {sql}\nERROR: {error}");
                    -1
                }
            }
        };

        assert_eq!(count(&[]), 5);
        assert_eq!(
            count(&[TransformStep::filter("score", FilterOp::Gte, "20")]),
            3
        );
        assert_eq!(
            count(&[TransformStep::filter("name", FilterOp::Contains, "a")]),
            2
        );
        assert_eq!(
            count(&[TransformStep::filter("score", FilterOp::IsNull, "")]),
            1
        );
        assert_eq!(count(&[TransformStep::sort("score", true)]), 5);
        assert_eq!(count(&[TransformStep::drop_column("name")]), 5);
        assert_eq!(count(&[TransformStep::rename_column("dept", "team")]), 5);
        assert_eq!(
            count(&[TransformStep::cast_column("score", SimpleDType::Float64)]),
            5
        );
        assert_eq!(
            count(&[TransformStep::drop_duplicates(Some(vec![
                "dept".to_string()
            ]))]),
            3
        );
        assert_eq!(count(&[TransformStep::drop_duplicates(None)]), 5);
        for strategy in [
            FillStrategy::Literal("0".to_string()),
            FillStrategy::Zero,
            FillStrategy::Mean,
            FillStrategy::Forward,
            FillStrategy::Backward,
        ] {
            assert_eq!(count(&[TransformStep::fill_null("score", strategy)]), 5);
        }
        assert_eq!(
            count(&[TransformStep::group_by(
                vec!["dept".to_string()],
                vec![("score".to_string(), AggFunc::Sum)],
            )]),
            3
        );
    }

    #[test]
    fn scripts_include_sql_and_python() {
        let steps = vec![TransformStep::drop_column("name")];
        let path = Path::new("x.csv");
        let sql = to_sql_script(path, SourceFormat::Csv, &steps).unwrap();
        assert!(sql.trim_end().ends_with(';'));
        let python = to_python_duckdb(path, SourceFormat::Csv, &steps).unwrap();
        assert!(python.starts_with("import duckdb"));
        assert!(python.contains("EXCLUDE (\"name\")"));
    }
}
