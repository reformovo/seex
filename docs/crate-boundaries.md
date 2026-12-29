# Crate boundaries

Only [`seex`](../crates/seex/src/lib.rs) is a published Rust crate. Start at
its public `Client` and `RunHandle` for writing or `Reader` for discovery and
charts. The [Python package](../python/seex/) and desktop app are separate
consumers; neither depends on the other.

| Location | Responsibility |
| --- | --- |
| `crates/seex/src/model` | IDs, Steps, Runs, points, summaries and evidence types. |
| `crates/seex/src/storage` | Local store configuration, locks, DuckDB/DuckLake access, catalog, Parquet and sampling. |
| `crates/seex/src/engine` | Run ownership, queue admission, background writes, diagnostics and finalization. |
| `crates/seex/src/{client,reader}.rs` | Public Rust options, validation, lifecycle, queries and error mapping. |
| `crates/seex-python` | PyO3 conversion and exceptions for the Python Run API. The CLI launches the Viewer. |
| `crates/seex-plot` | Geometry, scales, hit testing and brush interaction, independent of GPUI and storage. |
| `crates/seex-app` | macOS GPUI app, source configuration, read workers, analysis Views and workbench persistence. |

Storage depends on the model, not on the engine or UI. DuckDB, DuckLake,
PyO3, GPUI and plot implementation types stay out of public SDK signatures.
[Package smoke](../scripts/package_smoke.py) builds and tests the standalone
Rust package outside the workspace.

## Following a request

- **Write:** Python `seex.init` or Rust `Client::start_run` → `RunHandle` →
  engine reporter → storage writer. See [storage and recovery](native-storage-boundary.md).
- **Read:** the Viewer session uses `PanelReadCoordinator` to group Runs by
  source. Background workers call the Reader. Results are combined in selection
  order; cancelled or outdated generations cannot overwrite newer results.
- **Display:** `ViewerApp` routes commands. `WorkbenchSession` owns Views,
  source state and persistence. `AnalysisWorkspace` schedules visible charts
  and draws from snapshots. `WorkbenchInteraction` holds transient cursors and
  emphasis. The Inspector reads summaries separately from chart sampling.

See the [comparison semantics](comparison-semantics.md) and
[SDK decision](adr/0015-unified-rust-sdk-performance-preserving-migration.md).
