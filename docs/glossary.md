# Seex glossary

## Training and storage

- **Native store:** one local SQLite WAL catalog and its DuckLake-managed data.
  A directory of Parquet files alone is not a store.
- **Project:** a namespace for related Runs in a store.
- **Run:** one training execution. Its ID is unique within a store. A running
  Run may be resumed if no writer owns it. Finished and failed are terminal.
- **Metric key:** the name a trainer reports, such as `train/loss`. A **series**
  consists of the observations for one Run and key.
- **Observation** (metric point): a numeric value at a Step, with an observation
  timestamp and an ingestion timestamp. Repeating a Step adds an observation;
  it does not correct an earlier one.
- **Report:** one logging call. Its metrics enter the queue together or not at
  all. A queued report is not yet durable. A persisted observation may still
  be inline in DuckLake before it reaches Parquet.
- **Terminal intent:** the first requested outcome, finished or failed. All
  handles for that Run share this choice while finalization is retried.
- **Summary** (metric aggregate): count, extrema and an observed value at the
  highest Step of a series. A chart may contain far fewer points.

## Viewer

- **Data source:** a local store configured for the Viewer. A **source alias**
  identifies it independently of its machine-local path. A Run reference
  includes the alias, Project ID and Run ID.
- **Workbench:** the collection of named Analysis Views and shared organization
  and layout. The workbench document stores references, not training data.
- **Analysis View:** a selection of Runs, metric panels and a shared viewport.
  A **metric panel** shows one key across the selected Runs.
- **Baseline:** the optional reference Run for comparisons in one View.
- **Pinned:** a Run grouped separately within a View, or a Project grouped
  separately across the workbench. Pinning a Project does not pin its Runs.
- **Archived:** hidden from normal listings across Views. Archiving a Project
  or Run does not delete data or change Run status.
- **Overview:** a curve over the full non-negative Step axis. **Detail** is a
  new read for a narrower viewport when the overview lacks resolution.
- **Inspector:** whole-series evidence for the selected metric, independent
  of the zoom level. See [charts and comparisons](comparison-semantics.md).
