# Seex

Seex (pronounced “six”, `/sɪks/`) is a local-first training metrics tracker
backed by Rust, PyO3, DuckDB, and DuckLake.

> [!IMPORTANT]
> Experimental. Seex is in the 0.x line. Pre-1.0 releases do not promise
> store, API, or machine-output compatibility; breaking changes between 0.x
> releases will not preserve compatibility, and compatibility and migration
> commitments begin with the future 1.x line.

Seex 0.1.0b7 beta surface:

- use the typed Run writing surface from Python or Rust
- log run-scoped numeric metric mappings with explicit or implicit steps
- keep chart reads in the native Rust Reader and Viewer
- store Runs in a local SQLite WAL catalog with DuckLake-managed local data
- inspect Step-aligned multi-Run curves, up to 16 Runs and 1,024 points per curve
- preserve every repeated Step observation in the append-only v5 store
- keep the Parquet schema as the long-term compatibility boundary

Install the Python beta with `pip install seex==0.1.0b7`, or add the Rust SDK
with `cargo add seex@0.1.0-beta.7`.

Known limits: this release opens only native v5 stores created with the bundled
SQLite catalog and local data path. Legacy DuckDB catalogs, S3 data paths, and
older store formats are rejected without migration. Charts are Step-only; the
Elapsed time control is visibly disabled. See the
[0.1.0b7 release notes](docs/release-notes/0.1.0b7.md) for the full
compatibility and performance limits.

## Quickstart

```python
import seex

with seex.init(project="training", dir="runs", id="baseline") as run:
    run.log({"train/loss": 0.25, "samples": 64})  # Step 0
    run.log({"train/loss": 0.125})                # Step 1
```

A successful log call queues the whole mapping; it does not wait for disk.
Exiting the context drains the writer and finalizes the Run. Use another ID
(or omit `id`) to repeat the example: a finished Run cannot be reopened for writing.

Omitting `step` advances the Run's Step cursor. An explicit `step=7` does **not**
advance it by default. Use `step=7, commit=True` to make the next implicit Step 8.
Here `commit` controls the cursor, not persistence. Repeated Steps add observations.

## Open the Viewer

The Python wheel provides the `seex` launcher, not the Viewer. On Apple Silicon
macOS, install the Viewer separately. From the directory containing `runs/`:

```console
brew install reformovo/tap/seex-app
seex app runs
```

The argument selects where to load and save the workbench. On first launch,
choose **File → Sources… → Add Sources…**, select the `runs` directory (not
`runs/.seex`), check `training` and click **Save**. Select the `baseline` Run
and choose `train/loss`. See [Viewer setup and workbenches](docs/viewer-workbench.md).

The Reader samples long curves using native LTTB. Charts omit non-finite
observations; `source_count` counts finite observations in range. The Inspector
uses [whole-series summaries](docs/comparison-semantics.md), not sampled points.

GitHub prereleases provide the ad-hoc-signed macOS ARM64 files
`Seex-macos-aarch64.zip` and `Seex-macos-aarch64.zip.sha256`. After verifying
the checksum, extract the archive and open `Seex.app`. Direct downloads are not
Apple-notarized and may require a one-time Gatekeeper approval. The Homebrew
Formula builds the app bundle from source and also exposes `seex-app` on
`PATH`; the Python wheel and Viewer remain separate artifacts.

## Local storage and Run lifecycle

By default, Seex stores local state under `./.seex` and uses the
`"uncategorized"` Project. The example uses `runs/.seex` and `"training"`.

Use `resume=True` or `resume="allow"` to resume a matching active Run or create
it when missing. `resume="must"` requires an explicit `id` and an existing
resumable Run. The default, `resume=None`, creates a new Run.

Seex does not discover or migrate legacy `.pulseon` state. Existing legacy
directories remain untouched; initialize a new `.seex` store instead.

The store root, catalog and data must be local paths. For a **new** store,
storage settings can live in `<dir>/.seex/config.toml`. Paths in that file are
relative to `dir`, not to the hidden directory:

```toml
schema_version = 1
catalog_backend = "sqlite"
data_path = "data"
```

Explicit `Settings` override the file. Unlike paths in TOML, relative paths
passed directly to the SDK start at the process working directory:

```python
import seex

settings = seex.Settings(data_path="experiment/data", metric_queue_capacity=65536)
with seex.init(project="training", dir="experiment", settings=settings) as run:
    run.log({"train/loss": 0.25})
```

`run.finish()` marks the Run finished; a non-zero exit code marks it failed.
A normal context exit finishes the Run, while an exceptional exit marks it
failed and preserves the original exception. Finalization drains accepted
metrics and releases native writer resources.

## Development

- [Docs index](docs/README.md)
- [Charts and comparisons](docs/comparison-semantics.md)
- [Project map and checks](AGENTS.md)
- [Native storage boundary](docs/native-storage-boundary.md)
- [Glossary](docs/glossary.md)
- [Roadmap](docs/ROADMAP.md)
- [ADRs](docs/adr/)

## Runtime dependencies

- DuckLake is installed and loaded by the native engine because it is required
  for native storage.
- Curve sampling uses the bundled Seex-native LTTB selector; no external DuckDB
  LTTB extension is required. Chart queries require an explicit `max_points`
  from 2 through 1024, and the bound is strict.
- Seex embeds DuckDB 2.0.0 (via `duckdb-rs` 1.20000.1). DuckDB extension binaries
  are specific to a DuckDB version and platform; the bundled native path installs
  the matching `ducklake` extension on first open, and offline deployments must
  provide it. Stores keep the SQLite catalog and Parquet layout, so the engine
  upgrade needs no store migration.
