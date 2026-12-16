//! DuckDB connections, schema reads and row pages.
//!
//! Every query opens its own in-memory connection with a fixed memory limit.
//! Large sorts, groupings and deduplications spill to a temporary directory
//! instead of growing past that limit.

use duckdb::Connection;
use duckdb::types::Value;

use crate::engine::{ColumnInfo, EngineError, EngineResult};

/// Default memory limit for one query.
pub const DEFAULT_MEMORY_LIMIT: &str = "2GB";

/// Open a connection with the memory limit and a spill directory.
pub fn connect() -> EngineResult<Connection> {
    let connection = Connection::open_in_memory()?;
    let spill = std::env::temp_dir().join("vannus-spill");
    let spill = crate::engine::sql::quote_literal(&spill.to_string_lossy());
    connection.execute_batch(&format!(
        "SET memory_limit = '{DEFAULT_MEMORY_LIMIT}'; \
         SET temp_directory = {spill}; \
         SET preserve_insertion_order = true;"
    ))?;
    Ok(connection)
}

/// Column names and types of a query, without reading its rows.
pub fn query_schema(connection: &Connection, query: &str) -> EngineResult<Vec<ColumnInfo>> {
    let mut statement = connection.prepare(&format!("DESCRIBE {query}"))?;
    let rows = statement.query_map([], |row| {
        Ok(ColumnInfo {
            name: row.get::<_, String>(0)?,
            dtype: row.get::<_, String>(1)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Exact row count of a query.
pub fn query_count(connection: &Connection, query: &str) -> EngineResult<usize> {
    let count: i64 =
        connection.query_row(&format!("SELECT count(*) FROM ({query})"), [], |row| {
            row.get(0)
        })?;
    usize::try_from(count).map_err(|_| EngineError::Other(format!("bad row count {count}")))
}

/// One window of rows, already formatted as cell text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TablePage {
    columns: Vec<String>,
    rows: Vec<Vec<Option<String>>>,
}

impl TablePage {
    /// Build a page from column names and rows of cell text.
    pub fn new(columns: Vec<String>, rows: Vec<Vec<Option<String>>>) -> Self {
        Self { columns, rows }
    }

    /// Number of rows.
    pub fn height(&self) -> usize {
        self.rows.len()
    }

    /// Column names in order.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Cell text, or `None` for a null or a missing cell.
    pub fn cell(&self, row: usize, column: usize) -> Option<&str> {
        self.rows.get(row)?.get(column)?.as_deref()
    }

    /// Cell text by column name.
    pub fn cell_by_name(&self, row: usize, name: &str) -> Option<&str> {
        let column = self.columns.iter().position(|column| column == name)?;
        self.cell(row, column)
    }
}

/// Read `length` rows starting at `offset`.
pub fn query_page(
    connection: &Connection,
    query: &str,
    offset: usize,
    length: usize,
) -> EngineResult<TablePage> {
    let mut statement = connection.prepare(&format!(
        "SELECT * FROM ({query}) LIMIT {length} OFFSET {offset}"
    ))?;
    let mut rows = statement.query([])?;
    let columns = rows
        .as_ref()
        .map(|statement| statement.column_names())
        .unwrap_or_default();
    let width = columns.len();
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut cells = Vec::with_capacity(width);
        for index in 0..width {
            cells.push(format_value(row.get::<_, Value>(index)?));
        }
        out.push(cells);
    }
    Ok(TablePage::new(columns, out))
}

/// Format a DuckDB value as cell text. Null becomes `None`.
pub fn format_value(value: Value) -> Option<String> {
    Some(match value {
        Value::Null => return None,
        Value::Boolean(value) => value.to_string(),
        Value::TinyInt(value) => value.to_string(),
        Value::SmallInt(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::BigInt(value) => value.to_string(),
        Value::HugeInt(value) => value.to_string(),
        Value::UTinyInt(value) => value.to_string(),
        Value::USmallInt(value) => value.to_string(),
        Value::UInt(value) => value.to_string(),
        Value::UBigInt(value) => value.to_string(),
        Value::Float(value) => value.to_string(),
        Value::Double(value) => value.to_string(),
        Value::Text(value) => value,
        other => format!("{other:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_schema_count_and_pages() {
        let connection = connect().unwrap();
        let query = "SELECT * FROM range(1001) t(id)";
        let schema = query_schema(&connection, query).unwrap();
        assert_eq!(schema.len(), 1);
        assert_eq!(schema[0].name, "id");
        assert_eq!(query_count(&connection, query).unwrap(), 1001);

        let page = query_page(&connection, query, 500, 500).unwrap();
        assert_eq!(page.height(), 500);
        assert_eq!(page.cell(0, 0), Some("500"));
        assert_eq!(page.cell_by_name(499, "id"), Some("999"));
        assert_eq!(page.cell(0, 9), None);

        let last = query_page(&connection, query, 1000, 500).unwrap();
        assert_eq!(last.height(), 1);
    }

    #[test]
    fn nulls_format_as_none() {
        assert_eq!(format_value(Value::Null), None);
        assert_eq!(format_value(Value::Int(4)), Some("4".to_string()));
        assert_eq!(format_value(Value::Text("a".into())), Some("a".to_string()));
    }
}
