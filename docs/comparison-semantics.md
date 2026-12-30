# Charts and comparisons

Select a metric and up to 16 Runs in a Viewer Analysis View. The same Run ID
in two data sources identifies two different Runs. Selection, pinning and the
optional baseline affect the View, not the stored observations. Saved Views
can retain unavailable or excess references; the chart and Inspector use the
first 16 non-archived Runs found in the configured catalogs.

## Reading a curve

- Step is the supported axis. Rust `MetricRange::Steps { start, end }` means
  `start <= step < end`. Viewer viewports include both endpoints: Steps 10
  through 20 request `[10, 21)`. At the maximum Step the upper bound is omitted.
  There are no synthetic samples or out-of-range neighbors.
- The Reader's chart query filters out non-finite values and orders observations by Step.
  Equal Steps remain distinct; their relative order is unspecified.
  `source_count` counts finite observations in the requested range.
- `MetricQuery` requires `max_points` from 2 through 1,024. Short series retain
  every observation. Longer series use Largest Triangle Three Buckets (LTTB)
  to select real observations, including the endpoints. Sampling is for
  display and does not guarantee that every local extremum survives.
- The Viewer reads the overview first. Zooming into a sampled curve may
  request detail for that viewport. Changing window width changes drawing,
  not the query. A `sampled` label means at least one visible curve has fewer
  returned points than source observations.
- At a shared cursor each Run contributes its nearest displayed sample. A
  delta subtracts the baseline value at that same cursor, not an interpolation.
  The actual matching Steps can differ across Runs.

## Reading original observations

For analysis, `Reader::observations` and [`seex points`](../README.md#read-raw-observations-as-json)
read one Run's requested keys together from DuckLake, including committed inline
rows. They use the same half-open Step bounds, but neither sample nor drop
non-finite values. Equal Steps are not ordered by write time. Matching two
metrics requires an explicit policy for missing or repeated Steps: there is
no implicit join, interpolation or last-write-wins rule. A running or failed
Run may have only partial observations.

## Reading the Inspector

The Inspector uses whole-series summaries, not the displayed subset. Counts
include repeated Steps. The last Step is the maximum Step; if it occurs more
than once, the last value is one observation there, not a promise of write
order. A missing metric is unavailable, not zero.

For example, logging `loss=2` and `loss=5` at Step 7 gives count 2, minimum 2,
maximum 5 and last Step 7. Either 2 or 5 may be the last value. Zooming away
from Step 7 can yield an empty curve without changing that summary.

Finished Runs have complete curve evidence. Running and failed Runs have
partial evidence with a lifecycle reason. An empty chart range does not imply
a missing metric. For Inspector evidence, a missing summary is unavailable
and a non-finite last value is invalid. No automatic ranking or winner is
computed by the Reader.
