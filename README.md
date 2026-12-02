# Data Wrangler

A native desktop data-wrangling application built with Rust, GPUI Kit, and Polars. It opens CSV, TSV, and Parquet files through lazy queries and renders large datasets through a virtualized table.

## Run

```sh
cargo run
```

Use **Open File** to choose a dataset. The first page and the exact row count load in separate background tasks.

## Features

- Lazy CSV, TSV, and Parquet loading
- Virtualized cells backed by a 12-page LRU cache, with 500 rows per page
- Filter, sort, group, deduplicate, drop, rename, cast, and fill-null transforms
- Cursor-based undo and redo without dataset snapshots
- Pipeline step enable, delete, and reorder controls
- Asynchronous column profiles with null, distinct, minimum, maximum, and mean statistics
- Background CSV and Parquet export with streaming sinks and an eager fallback
- Python Polars code generation through **Copy Python Code**

## Shortcuts

- **Cmd/Ctrl+O**: open a file
- **Cmd/Ctrl+Z**: undo
- **Cmd/Ctrl+Shift+Z**: redo

Right-click a column header for column actions. Click a column name in the Inspector to profile it.

## Test and check

```sh
cargo test
cargo clippy --all-targets
cargo fmt -- --check
```

The test suite includes lazy paging across a generated 100,000-row CSV. It does not measure interactive frame rates.

## Architecture

- `src/engine/`: GPUI-free lazy queries, transforms, cache, profiler, and export
- `src/state/history.rs`: linear undo/redo history
- `src/state/mod.rs`: workspace model and background task coordination
- `src/ui/`: native workspace, table, panels, and dialogs

The Polars engine does not import GPUI. Background tasks return to the foreground before they update GPUI entities. Revision and request identifiers reject stale results.

Development and test profiles strip symbols to keep the Polars/GPUI build within reasonable disk limits. macOS builds disable compact unwind output because the combined binary can exceed the linker’s compact-unwind limit.

## v0.1 scope

The application does not support inline cell editing, Excel workbooks, or a formula engine.
