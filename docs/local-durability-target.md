# Local Durability Target Class

Status: Current implementation note

Date: 2026-06-02

This document states the current local durability target for GRM
service-backed workspace storage. It is intentionally narrow. It describes what
the local gRPC workspace shell, CLI service-backed mode, MCP gRPC mode, Python
service mode, and Rust service client can rely on today when they use a
GRM-owned local workspace root.

It does not define a hosted durability class, a final workspace envelope
format, or a production service contract.

## Current Target

The supported target class is:

> single-writer local filesystem durability for GRM-owned service-backed
> workspaces, using local autocommit checkpoints plus an append log.

More precisely, after a supported workspace mutation returns successfully
through `ExecuteWorkspace`, the mutation's durable operation is present in
either the workspace checkpoint file or the workspace append log, assuming one
service process owns writes for that workspace file on a normal local
filesystem.

This is the same local durability family used by runtime workspace autocommit:
`Workspace::execute_runtime` executes a typed runtime request and appends the
durable operations returned by `SessionState::execute_runtime`.

## Workspace Files

Service-backed local workspaces are addressed by opaque workspace refs, not by
client-supplied server filesystem paths. The local service maps a workspace ref
to a file under the server-configured workspace root:

- binary workspace: `<workspace-ref>.bin`
- JSON workspace: `<workspace-ref>.json`
- append log: `<workspace-file>.log`
- backup checkpoint: `<workspace-file>.bak`
- advisory lock file: `<workspace-file>.lock`
- format migration log: `<workspace-file>.migrations.jsonl`
- format migration backups: `<workspace-file>.format-backups/<migration id>/`

Workspace files are in storage format version 0 (no header, the default) or
version 1 (a header in front of the same layout), and a workspace keeps its
version. See [Workspace Storage Format Versions](storage-format-versions.md).

Binary persistence is the default for checked service-backed clients and adapter
modes. JSON workspace persistence remains an explicit opt-in for debugging,
inspection, tests, and interoperability-friendly local workflows. JSON
interchange export/import is separate from workspace persistence; interchange
JSON moves graph data between tools and is not the primary durability target for
service-backed workspaces.

## Create, Open, Reopen

`CreateWorkspace` in local autocommit mode creates a fresh in-memory workspace,
maps the workspace ref to the local workspace file, enables autocommit, and
immediately writes a checkpoint. With `format_version = 1` it then runs the
recorded 0-to-1 format migration in-process, before the workspace is served.
Creating with an existing workspace ref is rejected if either persistence format
or its append-log, backup or migration-log companion state already exists. Use `OpenWorkspace` to resume an existing workspace. Create is
not an attach, reset, merge, or multi-writer operation.

`OpenWorkspace` with a workspace ref takes the workspace lock, loads the
checkpoint file, replays any complete append-log records after that checkpoint,
and then re-enables autocommit for future `ExecuteWorkspace` writes. Opening
keeps the workspace's storage format version.

Reopen behavior is covered by current service-backed smoke tests for the checked
operation subset: schema definition/listing, schema-aware node and edge CRUD,
simple find, traversal-backed `node.find` result shapes, `return=edge`,
explain/profile for typed find shapes through service-backed adapters, batch,
and close/reopen verification.

## Autocommit And Checkpoint Behavior

Enabling autocommit writes a checkpoint of the current workspace state. Later
successful mutations append durable operation records in order. Reads and
requests that return no durable operations do not write to the append log.

The current workspace autocommit implementation checkpoints again after 8
pending durable operation records. A checkpoint rewrites the workspace snapshot
atomically with a backup file and clears the append log. Append-log writes are
newline-delimited durable operation records; the implementation flushes and
syncs each appended record. On recovery, a final log record without a newline is
treated as a possible torn write and ignored, while earlier complete records
remain replay input. A malformed complete log record aborts load.

If an append fails, for example because the disk is full, the request returns an
error (`INTERNAL` over gRPC) and its change may or may not be on disk. The
in-memory state then holds a change that was not saved, so the next request from
any connection first cuts the failed record off the append log and reloads the
workspace from its checkpoint and log. This writes no checkpoint, so it does not
need free disk space. While that reload fails, every request on the workspace,
reads included, is refused (`UNAVAILABLE` over gRPC) and can be retried. Existing
handles keep working once the reload succeeds.

If the append succeeds but the checkpoint after it fails, the request succeeds,
because the change is already saved in the append log. The log is kept and the
checkpoint is retried on the next mutation; the service logs each failure.
Opening a workspace does write a checkpoint, so a service restarted on a nearly
full disk cannot open the workspace until space is freed.

Runtime workspaces, the gRPC service, the interactive CLI session, MCP local mode
and the embedded Python `Session` all share this behavior. They differ in these
ways:

- Only workspaces, the service and the CLI checkpoint after 8 records. MCP local
  mode and Python append until the session is loaded or imported into, or, in MCP,
  `grm_query` runs.
- MCP local mode and Python resume an existing file without writing a checkpoint,
  so they can start on a full disk.
- The CLI saves `tx.commit` as one log record. If that fails, the whole
  transaction is dropped.
- In the CLI, `help` and `session.exit` still work while a reload fails.

Loading or importing into an autocommitting session replaces the saved file. If
that fails, the session is reloaded and holds either the old content or the new,
never a mix.

A crash can also cut off an append. The partial record is ignored on load and
removed by the next append.

In Neo4j MCP mode, schema memory uses the same append log. A model is defined
only once it is saved: if the save fails, the tool returns the error and the model
is not defined. A batch that defines models saves them before its Neo4j
transaction is committed, and a failed save rolls the transaction back, so the
error means nothing was written and the batch can be retried.

Neo4j and the schema file are not saved as one step. If the Neo4j commit fails
after the schema was saved, the batch's models stay defined with no graph data,
and the error says to retry without the schema operations.

## Resending A Write

A write request can reach the service more than once, for example when a client or
proxy resends it after a dropped connection. Each copy is applied unless the
request carries an `idempotency_key`.

With a key, the first copy to be saved is applied. Later copies get the original
response with `replayed` set, and write nothing. Use a new key for each intended
write; reusing one for a different request is an error. A write that failed is not
remembered, so it can be sent again with the same key.

The service remembers the last 128 keyed writes per workspace, in memory, while
the workspace is loaded. A copy that arrives after a service restart, or after
every handle has closed, is applied again. Services older than this feature ignore
the key. Over MCP, the batch tools accept a key in gRPC mode only.

## Concurrency

The current implementation uses a single in-process mutex around the local gRPC
workspace service. That serializes requests inside one service process.

Every autocommit session, the service's included, also holds an exclusive
advisory lock on `<workspace-file>.lock` while it has the workspace open, and
the format migration takes the same lock. A second autocommit session or a
migration on a workspace that is in use, from this process or another, is
refused with "workspace in use". The lock is the operating system's whole-file
lock, released when the process ends. It keeps out other GRM runtimes, not
other programs, and it is not a lease, transaction manager, or distributed
coordination mechanism. On a file system without file locks, autocommit runs
unlocked, as before, and format migrations refuse to run.

## Guaranteed Today

Within the target class above, GRM currently supports:

- local create/open/reopen of service-managed workspaces by workspace ref
- binary workspace files by default for checked service-backed clients
- explicit JSON workspace files when selected by the caller
- checkpoint plus append-log recovery for complete durable operation records
- backup-file fallback when the primary checkpoint cannot be deserialized
- ignoring a truncated final append-log record during recovery
- an advisory lock that refuses a second autocommit session or a format
  migration on a workspace that is open
- storage format versions 0 and 1, with the 0-to-1 format migration taking a
  backup first and leaving a workspace that opens with the same data at every
  tested stopping point
- persistence of current durable source-of-truth state covered by durable
  operations: runtime schema definitions, node CRUD, edge CRUD, and typed batch
  graph operations
- rebuildable backend-maintained system index contents rather than treating
  those contents as durable source of truth

## Best-Effort Or Implementation-Dependent

These behaviors are useful and currently implemented, but should not be
overstated as broader product guarantees:

- Atomic checkpoint replacement depends on normal local filesystem rename and
  directory sync semantics.
- Backup recovery helps when the primary checkpoint is unreadable, but it is not
  a general corruption-repair system.
- Append-log sync gives local crash-recovery evidence for completed records, but
  it is not a full WAL with transaction IDs, epochs, checksums, or replay
  fencing.
- Docker Compose persistence depends on the `grm-workspaces` volume. Removing
  the volume removes local workspace files.
- The in-process service mutex serializes one running service instance. The
  workspace lock keeps out other GRM runtimes, but not other programs writing
  the same workspace file, and not GRM runtimes from before the lock existed.

## Not Supported Yet

The current local durability target does not include:

- hosted or cloud durability
- RBAC or per-operation authorization, quotas, audit, production certificate
  lifecycle, or service lifecycle management
- multi-writer coordination
- leases, or locking beyond the advisory workspace lock
- distributed consensus, replication, failover, or clustering
- network/shared-filesystem durability claims
- a final GRM workspace envelope format
- a full WAL/replay design with durable epochs, operation IDs, checksums,
  compaction metadata, or recovery reports
- guaranteed recovery from arbitrary file corruption, disk loss, or operator
  deletion
- universal backend portability or conformance guarantees
- Neo4j-backed service workspaces
- direct non-workspace RPC-family parity outside `ExecuteWorkspace`

## Future WAL/Replay Path

Future durability work should strengthen this local target by replacing the
current compact append-log mechanics with an explicit WAL/replay model:

- durable operation IDs or sequence numbers
- checkpoint and compaction epochs
- replay boundaries and recovery reports
- checksums or record integrity markers
- clearer handling for partial batches and malformed records
- failure-injection tests for interrupted writes and restarts
- eventual capability reporting for durability, snapshots, recovery, and
  multi-writer behavior

That work is the next improvement path. It is not current behavior.

## Related Docs

- [Durability Testing Note](durability-testing.md)
- [Workspace Storage Format Versions](storage-format-versions.md)
- [GRM gRPC Docker Quick Start](grpc-quickstart.md)
- [GRM gRPC Docker Service](grpc-docker-service.md)
- [Service Boundary Design Spike](service-boundary-design.md)
- [ADR 0005: Use Graph Workspaces And Durable Envelopes](adr/0005-graph-workspace-and-durable-envelope.md)
- [Import / Export](import-export.md)
