# Catalog application tables

Seex stores these tables in the local SQLite catalog alongside DuckLake
metadata. They are **not** DuckLake logical data tables or part of the
[Parquet schema](parquet-schema-contract.md). The authoritative definitions
and format checks are in [bootstrap.rs](../crates/seex/src/storage/bootstrap.rs).

| Table | Identity | Contents |
| --- | --- | --- |
| `seex_projects` | `project_id` | Name and creation time. |
| `seex_runs` | `run_id` | Project ID, name, status, creation and start times, nullable finish time. Status is `running`, `finished` or `failed`. |
| `seex_metric_keys` | `metric_key` | Store-wide key dictionary. A key need not occur in every Run. |
| `seex_series_directory` | `run_id, metric_key` | `pending` or `published`. Run-specific discovery lists published pairs only. |
| `seex_metric_aggregates` | `run_id, metric_key` | Derived whole-series summaries for terminal Runs. |
| `seex_storage_metadata` | `key` | Integer values including `format_version` (5) and `flush_pending` (0 or 1). |

Run IDs are unique across the store. A Project-scoped lookup checks the
Run's owner; `project_id` is not duplicated in metric-point Parquet.
The series directory records actual pairs, not the Cartesian product of Runs
and keys. [Writer recovery](native-storage-boundary.md) reconciles interrupted
publication and pending flushes.

## Summaries

Running Runs use committed `metric_points`. Terminal summaries are rebuilt
from observations, not chart samples. `effective_count` is the historical
column name for the total observation count. `min_value_f64` and
`max_value_f64` are extrema. `last_step` is the maximum Step, and
`last_value_f64` is an observation at that Step. Equal-Step order is not
stored. For scalar aggregates SQLite cannot represent, the writer substitutes
0.0 for non-finite results without changing the underlying facts.
