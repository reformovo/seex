# ADR 0013: Separate Model, Storage, Core, and Python Boundaries

## Status
Partially superseded by [ADR 0015](0015-unified-rust-sdk-performance-preserving-migration.md).
Standalone Parquet directories are no longer a Reader input. See the
[current storage boundary](../native-storage-boundary.md).

PulseOn originally separated product types, persistence, orchestration and
the Python extension into four crates. The split kept PyO3, DuckDB and
rendering types out of shared interfaces. At the time a common read trait
also supported both native stores and standalone Parquet datasets.

ADR 0015 replaces the requirement that model, storage, and core remain separate
Cargo packages. Their dependency direction, responsibilities, storage
boundaries, and prohibition on leaking PyO3, DuckDB, or rendering types remain
in force as module boundaries inside the public `seex` crate.

`pulseon-core` uses concrete storage types for other operations instead of
introducing speculative repository traits. `pulseon-chart-core` stays
domain-independent, and downsampling belongs to the storage query pipeline so
renderers never apply a second, non-equivalent reduction pass.
