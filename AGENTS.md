# Seex

Seex records local training runs and compares their curves in the desktop Viewer.
Start with the workflow that needs to change. Reproduce performance issues on
that workflow before adding complexity for scale.

## Working with agents

The lead is **Codex + Persistent**. Reuse the current lead. To start one in a
new checkout use `scripts/agent lead`, then `hc attach seex-lead`. Configure a
Persistent-capable Codex model locally. Herdr Core's `--keep` adds recovery;
it is not the reasoning mode.

Handle straightforward tasks directly. For independent work the lead chooses
**Codex + GPT**, **Claude Code + Claude**, or **Pi + DeepSeek Flash** per task.
Use Herdr Core (`hc --skill`, `hc templates`). Without a matching template,
examples from the lead terminal are:

```sh
scripts/agent review codex auto/gpt-6.2-sol 'Review the Reader diff. Read-only.'
scripts/agent docs claude sonnet 'Update the quickstart in README.md only.'
scripts/agent query pi magpie/opencode-go/deepseek-v4.1-flash 'Trace chart reads. Read-only.'
```

Use locally available model IDs. Workers share the checkout; give each a
separate scope. Continue local work, then `hc wait --children all`. Review
reports and diffs, integrate and test on the lead. Close only your own workers
with `hc kill ID` then `hc rm ID`. Herdr is not needed to build or test Seex.

## Project map

- `crates/seex` owns the Rust SDK, reporting, storage and Reader.
- `crates/seex-python` binds the SDK with PyO3. Keep `python/seex/_seex.pyi`
  in sync with Python-facing changes.
- `crates/seex-app` owns the macOS GPUI Viewer. `crates/seex-plot` owns geometry.
- [Storage](docs/native-storage-boundary.md) and [crate boundaries](docs/crate-boundaries.md)
  describe the current design. The [roadmap](docs/ROADMAP.md) covers product priorities.

## Data contracts

Native v5 uses a local SQLite WAL catalog and DuckLake-managed data. Reject
older stores on open. Each repeated Step is a separate observation and counts
in summaries. One writer owns a Run. Enqueueing a report and persisting it
are distinct events. See [ADR 0019](docs/adr/0019-append-only-metric-observations.md).

## Development

Use the pinned `rust-toolchain.toml` and `uv sync --group testing-extra --group linting`.
Run native tests in release mode because debug DuckDB aborts on DuckLake teardown.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --release --workspace --all-features
uv run --group linting ruff format --check python scripts tests
uv run --group linting ruff check python scripts tests
uv run pyright
uv run pytest
```
