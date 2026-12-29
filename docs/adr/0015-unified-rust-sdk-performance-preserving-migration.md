---
status: accepted
---

# Publish a single Rust SDK

Seex publishes one Rust crate, `seex`. The desktop app, Python extension and
plot library are private workspace crates. Within the SDK, model, storage and
engine are modules behind the public facade. This replaces the package split
in [ADR 0013](0013-separate-model-storage-core-and-python.md) without making
consumers install or coordinate separate implementation crates.

Storage depends on the model, and the engine coordinates storage. DuckDB,
DuckLake, PyO3, GPUI and plot implementation types stay out of public SDK
signatures. Module visibility, API tests and standalone packaging tests protect
these [boundaries](../crate-boundaries.md).

The [migration plan](https://github.com/reformovo/seex/blob/v0.1.0-beta.7/docs/adr/0015-unified-rust-sdk-performance-preserving-migration.md)
is complete. The [timing policy](0016-lightweight-performance-validation.md) is retired.
Current chart queries follow [append-only semantics](0019-append-only-metric-observations.md).
