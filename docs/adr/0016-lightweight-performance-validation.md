---
status: retired
---

# Performance validation during the SDK migration

The [former policy](https://github.com/reformovo/seex/blob/v0.1.0-beta.7/docs/adr/0016-lightweight-performance-validation.md)
standardized timing comparisons and rolling baselines during the migration.
It is retired. Synthetic scale targets do not describe the common training and
comparison workflows. Correctness belongs in regression tests. Investigate
[reproducible slow operations](../performance-validation.md) as needed.
