# Remote Training Architecture Notes

> Deferred by [ADR 0012](../adr/0012-defer-remote-training.md). This is a
> design exploration, not a feature of the [local store](../native-storage-boundary.md).

## Scenario

Trainers commonly rent compute from a GPU platform only for the duration of a
training job. The training machine is therefore an ephemeral execution
environment rather than the durable home of a Seex project.

The native SDK needs access to a local catalog and data. Moving only the
Parquet files would leave Run lifecycle, aggregate indexes, DuckLake metadata
and writer coordination on the training machine. Destroying the machine can
destroy the information needed to open the store.

## Proposed Direction

Separate the ephemeral training node from a stable Seex control service:

```text
ephemeral training node
  Seex SDK
  bounded queue / optional local spool
        |
        | batched HTTPS reports
        v
stable Seex service
  authentication, idempotency, run lifecycle, queries
  DuckDB/DuckLake writer
        |
        +-- catalog: persistent local volume (initially DuckDB or SQLite)
        +-- metric_points: S3-compatible Parquet data path
```

The training node should report domain data to the service. It should not
directly coordinate a shared DuckLake catalog. A service-owned writer avoids
putting shared transactions, distributed locking, catalog credentials, and
DuckLake snapshot coordination on every rented machine.

The initial service can remain a single instance with a persistent catalog
volume and reuse the current native engine. PostgreSQL catalog support,
distributed leases, and multi-instance availability are later concerns, not
requirements for proving the remote-training workflow.

This direction preserves the current product boundary in which catalog state
owns control-plane and query-index data while Parquet remains the durable open
boundary for metric facts. It changes where the native engine runs: the stable
service, rather than the ephemeral training node, owns it.

## Reliability Semantics

The remote protocol needs explicit states rather than treating a successful
local enqueue as remote durability:

- A queued report is still held by the training client.
- An acknowledged report has been durably accepted by the service.
- Run finalization succeeds only after all reports admitted before the close
  barrier have been acknowledged.

Each batch needs an idempotency identity, such as stable report identifiers or
a client session plus batch sequence. The client must retain unacknowledged
batches and safely retry them without changing effective metric results.

An optional local spool can survive a process restart or a temporary network
failure, but storage on an ephemeral instance does not survive destruction of
that instance. The true safety boundary is therefore service acknowledgment.
Frequent asynchronous upload can keep the potential loss window small without
blocking each training step.

There is an unavoidable trade-off: guaranteeing that an arbitrary immediate
machine termination cannot lose even the latest point requires synchronous
remote durability before training continues. That mode would add network and
storage latency to the hot path. The expected default should instead be
asynchronous batched metrics, while checkpoints and other large critical
artifacts use a separate explicit durability workflow.

During a prolonged outage, the client must not silently discard reports. Once
its bounded queue or spool is full, it needs an explicit policy such as raising
a queue-full error or applying configured backpressure.

## Open Questions

- Must the first version support live observation from another machine, or is
  post-run synchronization sufficient?
- What maximum metric-loss window is acceptable when a rental platform kills
  an instance without a shutdown notice?
- Is the stable service self-hosted by one trainer, provided as a managed
  Seex service, or both?
- Does one remote service initially represent one Seex project root, one
  user, or a future workspace containing multiple projects?
- Are model checkpoints and artifacts in scope, or does this design cover only
  the existing numeric metric model?
- Should a service ACK mean a successful DuckLake append, or should a future
  durable ingestion log become an earlier acceptance boundary?

The answers affect the domain language and may justify a future ADR. Until
they are resolved, terms such as "training node" and "Seex control service"
remain provisional and are not added to the project glossary.
