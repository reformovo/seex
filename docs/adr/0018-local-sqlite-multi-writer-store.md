---
status: accepted
---

# Use one local SQLite catalog for concurrent Run writers

The native store uses one SQLite WAL catalog with DuckLake-managed local data.
Multiple processes may write different Runs while Readers observe committed
snapshots. An advisory lock allows only one writer for each Run. Catalog
writes take a short cross-process lock and use fresh DuckLake connections:
another process's inline flush can invalidate an open connection's snapshot.

Python and Rust reject DuckDB catalogs and remote data paths. This narrows the
[backend](0008-catalog-backend-portability.md) and [object storage](0009-s3-data-path.md)
decisions to make local crash recovery testable.

[ADR 0019](0019-append-only-metric-observations.md) replaced the original format
marker with `format_version = 5`. Readers and writers reject missing or different
markers. Writer open retries an interrupted flush only when `flush_pending` is
set: even an empty unconditional flush can advance DuckLake snapshots.
See [storage and recovery](../native-storage-boundary.md).
