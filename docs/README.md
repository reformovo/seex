# Seex documentation

Start with the [quickstart](../README.md) to record a Run and open the Viewer.
The [roadmap](ROADMAP.md) describes the workflows to improve next.

## Current behavior

- [Glossary](glossary.md) — how a store, Project, Run, series and View relate.
- [Viewer setup and workbenches](viewer-workbench.md) — add sources, restore
  Views and share a layout without embedding training data.
- [Charts and comparisons](comparison-semantics.md) — Step ranges, sampling,
  missing metrics and the difference between a curve and a summary.
- [Storage](native-storage-boundary.md) — configuration, writing, finalization,
  concurrent readers and recovery.
- [Catalog tables](catalog-application-tables.md) and [Parquet schema](parquet-schema-contract.md)
  — internal state versus the format of flushed data.

## Development

- [Project map and checks](../AGENTS.md) and [crate boundaries](crate-boundaries.md).
- [Viewer design references](viewer-zed-ui-reference.md).
- [Investigating slow operations](performance-validation.md).
- [DuckDB 2.0 build notes](reference/duckdb-2.0-upgrade.md), including why tests use release mode.
- [Release runbook](releasing.md) and [release notes](release-notes/).

## History

[Decision records](adr/) explain choices at the time they were made. Older records
refer to [PulseOn](adr/0014-rename-pulseon-to-seex.md), earlier store formats or
retired APIs. For the current store see [ADR 0018](adr/0018-local-sqlite-multi-writer-store.md)
and [ADR 0019](adr/0019-append-only-metric-observations.md).

[Drafts](drafts/) are design explorations. Historical scale experiments and
measurement reports remain in the [0.1.0b7 archive](https://github.com/reformovo/seex/tree/v0.1.0-beta.7/docs/reference).
