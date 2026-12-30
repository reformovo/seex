# ADR 0020: Keep Agent-created analysis tools separate from training records

## Status

Accepted for the product boundary. [Spec 0001](../specs/0001-agent-workspace.md)
is a draft, not a shipped feature. This decision does not select a host or
authorize execution of generated code.

## Context

Two local prototypes answered different questions: which Run fits a memory
budget, and whether validation loss recovered after a warning. A Run summary
can answer the first question. The second needs original observations and
an explicit rule for pairing them. Neither rule belongs to the trainer.

Both tools ran in Herdr, but each needed its own installation. A surviving
terminal or tab does not prove that a researcher can reopen an edited tool
after the Agent session ends.

## Decision

- **Seex records facts.** The SDK and Reader remain usable without a model,
  Herdr or the Viewer. Tools consume the Reader through supported interfaces,
  initially [`seex read`](../../README.md#read-training-summaries-as-json) and
  [`seex points`](../../README.md#read-raw-observations-as-json) in this checkout.
  Tools do not query catalog tables or enumerate Parquet files themselves.
- **The Agent designs the analysis.** The question determines the computation,
  evidence, controls and presentation. A one-off answer need not create a tool.
  Changing an analysis rule does not change observations, Run status or the SDK.
- **The local workspace keeps the user's tool.** Preserve the approved definition,
  source references and analysis settings independently of the conversation.
  A host provides interaction and execution. Reopening must not require a model
  to reconstruct the tool. Keep the evidence for a particular result separate
  from the tool definition: a later read can include backfilled observations.
  A saved result is not a fresh read, and a sampled curve is not the raw data.

This extends the original [product scope](0001-product-scope.md) outside the
SDK. It preserves the [desktop Viewer](0011-desktop-first-curve-viewer.md),
[SDK boundary](0015-unified-rust-sdk-performance-preserving-migration.md) and
[native v5 semantics](0019-append-only-metric-observations.md). A generated
tool is not a Viewer Analysis View. The existing [Workbench document](../viewer-workbench.md)
is not an executable format.

## Alternatives and consequences

Adding a built-in panel per question would make each new analysis a product
release. A chart DSL would commit us to a vocabulary before we know which
interactions recur. Storing only prompts would make reopening depend on a
model producing the same program. Keeping the tool instead means the host
must be able to review a revision without replacing the last working version.

Herdr is a candidate host, not a runtime dependency of recording or reading.
A Herdr Mod can run commands and use the network. A read-only data interface
does **not** make generated code read-only. Before executing generated tools
on user data, a separate decision must explain how the chosen host handles
review before execution, permissions, changed code and failed revisions.
If the host runs a candidate merely to preview it, that preview is execution.
The storage location and tool format remain open. No new native tables,
plugin API, background service or compatibility promise follows from this ADR.
