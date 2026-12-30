# Native storage

A Seex store is a **local SQLite WAL catalog plus DuckLake-managed data**.
DuckDB is the embedded query engine, not the catalog backend. DuckLake owns the
`metric_points` table, snapshots, inline data and file inventory. Seex owns
Run lifecycle, the [catalog application tables](catalog-application-tables.md)
and the [Parquet schema](parquet-schema-contract.md).

## Opening a store

Under the root passed to `seex.init(dir=...)` or the Rust builders, the defaults are:

```text
.seex/
  config.toml      optional settings (schema_version = 1)
  catalog.sqlite   DuckLake metadata and Seex tables
  data/            DuckLake-managed local files
```

Storage settings resolve per key: explicit options, project `.seex/config.toml`,
`$HOME/.seex/config.toml`, then defaults. File-relative paths start at the
project root or home, not inside `.seex`. Explicit relative paths start at the
working directory. Only `sqlite` and local filesystem paths are supported;
URIs are rejected for the store root, catalog and data. The SDK does not manage
[Viewer workbenches](viewer-workbench.md) or object storage.
The matching DuckLake extension must be available to DuckDB, including offline.

The [read-only CLI](../README.md#read-training-summaries-as-json) takes an
explicit source root. Without a project config it uses only that root's
default catalog and data, never another store selected by user settings.
With a project config, the usual per-key configuration rules apply.

A writer can create a store. A Reader opens an existing catalog read-only and
does not initialize or repair it. Both check `format_version = 5`, which is
distinct from the configuration schema version. Missing or older store markers
are errors, not an invitation to migrate or recreate the catalog.

## From a logging call to persisted observations

1. The SDK validates the whole metric mapping and admits it to a bounded
   in-process queue. If admission fails, no part of the call or Step advance
   is accepted. A successful return is **not** a disk commit. Process loss
   may lose queued reports; inspect diagnostics for writer errors.
2. The background writer records new series as `pending`, appends the batch
   through DuckLake, then publishes those series. The directory and facts
   have separate commits. On writer open, pending entries with facts become
   published; empty entries and orphaned keys are removed.
3. A committed observation is readable even when still inline. Reading a file
   glob would miss inline rows and ignore DuckLake snapshot membership.
   Repeated Steps are independent observations. Neither timestamps nor file
   positions choose a winner. See [ADR 0019](adr/0019-append-only-metric-observations.md).

## Ownership, finish and recovery

Different processes can write different Runs. An advisory lock permits one
writer per Run, scoped to the catalog rather than a spelling of its path.
Project creation and catalog writes have their own guards. Writers take a
catalog lock and use fresh connections for batches and flushes: another
process may have changed DuckLake's inline tables since the last operation.
See [ADR 0018](adr/0018-local-sqlite-multi-writer-store.md) and the
[multi-process tests](../crates/seex/tests/multi_writer.rs).

The first public finish or fail request fixes the outcome across cloned
handles and closes admission. Finalization drains the writer, flushes inline
points and rebuilds the Run's summaries. It then commits the terminal status,
finish time and `flush_pending` marker together, releases Run ownership and
completes the pending flush. A successful flush clears the marker. A matching
request can retry unfinished work; a conflicting outcome is rejected.
A later writer open also retries a marked flush, not an unconditional one.
See [ADR 0017](adr/0017-lock-run-terminal-intent.md).

`Client::shutdown` drains the client without choosing a terminal status for
unfinished Runs. An unowned running Run can be resumed. Its implicit cursor
comes from the greatest persisted Step, not from the lost process's queue.

## Reading

The Rust Reader handles discovery, [raw observations, curves and summaries](comparison-semantics.md).
The Viewer reads on background workers and ignores results that have been
superseded. Neither the Viewer nor Python owns SQL, file selection or store
recovery. Moving or backing up a store requires its catalog **and** data;
individual Parquet files do not carry Project membership or Run lifecycle.
