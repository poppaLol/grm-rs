# GRM Service API

For the schema-guided migration example and optional Docker cold-backup helper,
see [Migrating Neo4j data to GRM](../docs/neo4j-to-grm.md).

`grm-service-api` is the first split-ready home for GRM's future typed service
contract. It lives in the monorepo per ADR 0002, but the crate is deliberately
client-facing: it contains protobuf source files, generated DTOs, and typed
conversion helpers, not daemon internals.

The proto skeleton mirrors the current structured runtime boundary:

- `RuntimeRequest` maps to schema, node, edge, query, select, explain/profile,
  batch, and durability/admin request families.
- `RuntimeResponse` maps to family-specific response messages.
- `RuntimeDispatchOutcome::durable_ops` maps to `DurableMutationOutcome` on
  write responses. Read responses omit durable mutation fields.

Generated protobuf DTOs are build-checked and can be converted into the
service/runtime request shape. Tests prove generated schema and batch requests
can execute through `SessionState::execute_runtime`; batch execution reuses the
existing runtime batch path and preserves grouped durable operation metadata.
`GrpcWorkspaceClient` also exposes Rust-facing helpers for the checked
workspace subset, so callers can use `define_node`, `schema_list`,
`create_node`, `find_nodes` for node-only results, `find_node_results` for
node.find node-or-edge results, `select` for rows of several columns,
`create_edge`, `find_edges`, and `apply_batch` without assembling generated
protobuf messages by hand. The generated proto
module remains public for lower-level callers.
A minimal local gRPC shell exposes the workspace RPCs over the same generated
contract and delegates to `InProcessWorkspaceService`. The shell can also bind
opaque `WorkspaceRef` values to local autocommit workspace files under a
server-configured root, letting generated clients create, execute, close, and
reopen a durable local workspace without sending server filesystem paths.
Generated-client and ergonomic-client tests also exercise the practical
MCP-Neo4j CRUD parity subset through `ExecuteWorkspace`: schema define/list,
schema-aware node and edge CRUD, simple find, batch, and reopen verification.

The contract does not expose CLI command text as a query surface. Query,
traversal, select, explain, and profile requests are typed request messages.

### Select

`select` is the typed request that returns rows of named columns for a
traversal: one row per matched path, each cell a node, an edge, a typed value
or null (ADR 0017, step 1). `grm_rs::SelectRequest` documents what it means.
It is sent as `RuntimeRequest.select` inside `ExecuteWorkspace` and answered
as `RuntimeResponse.select`; `GrpcWorkspaceClient::select` does both and
returns `grm_rs::SelectResponse`.

- Filter values are typed `PropertyValue`s, as in a find. The service does
  not guess a value's type and takes no query text.
- A select needs the permissions of a find over the same root and steps:
  `node.read` on the root model, and for each step `traverse`, `edge.read` on
  its link and `node.read` on the model at its end. Columns, order terms and
  filters name positions of that traversal, so they read no other model. The
  secured profile requires every step to name its link, as it does for a
  find. The audit record lists those reads.
- `limit` and `offset` bound the rows returned, as in a find. The service
  sets no limit of its own on either.
- The service bounds the paths one select may match: 100,000 unless
  `GRM_SERVICE_MAX_SELECT_PATHS` (a whole number from 1) or
  `ServiceSecurityConfig::with_max_select_paths` says otherwise, in every
  security profile. A select over the bound is answered
  `RESOURCE_EXHAUSTED`, the code the batch operation limit uses, with a
  message that names `max_select_paths`, its value, the step that went over
  and how to narrow the request. It returns no rows. The audit record has it
  as a runtime failure with the reason `LimitExceeded`. `grm_rs::SelectRequest`
  documents what is counted. Finds are not bounded by it.
- A select with `aggregates` groups its matched paths by its `columns` and
  returns one row per group: `count`, `count distinct`, `sum`, `min`, `max`
  and `avg`, each named by a typed message, with no expression text (ADR
  0017, step 2). The value of an aggregate is an ordinary value cell of the
  type its column declares. A function given a field of a type it does not
  take, and an `int` or `float` total outside its type's range, are answered
  `INVALID_ARGUMENT` with a message that names the aggregate.
- An aggregate is bounded by the paths it reads, not the rows it returns.
  `limit` and `offset` count groups and never let an aggregated select stop
  early, so one over the path bound is answered `RESOURCE_EXHAUSTED`
  whatever its limit. There is never a total over part of the data.
- `SelectRequest.aggregates` (field 11) is an addition: a request without it
  is the plain select it always was. A service built before it does not read
  it and answers the plain select; `GrpcWorkspaceClient::select` sees that
  the answer lacks the aggregates' columns and reports not supported.
- A null cell is its own arm of `SelectCell`. A cell with no arm set is a
  kind the reader does not know, and the Rust client refuses it.
- Explain and profile do not take a select.
- A service built before select does not know the request. It answers
  `INVALID_ARGUMENT`, saying the field `RuntimeRequest.request` is missing;
  `GrpcWorkspaceClient::select` reports that as not supported.

The CLI, the Python bindings, MCP (`grm_select`) and the Flight Deck gateway
all send a select through this request. Each reads its own input (command
text or structured arguments) into the typed request, and types filter values
it holds as text from the schema, before it is sent: the service takes typed
values only and never query text.

Durability/admin messages avoid client-supplied server filesystem paths. The
public skeleton uses managed snapshot handles and bytes for import/export; local
path-based CLI behavior remains an adapter concern.

This crate does not implement a daemon, choose hosted transport/TLS/auth policy,
or add new graph mutation/query semantics. Direct non-workspace RPCs remain
explicit unsupported surfaces in the local gRPC shell until implemented and
tested.

Run the local workspace shell and generated-client walkthrough with:

```bash
cargo run -p grm-service-api --bin grm-local-workspace-server -- 127.0.0.1:50051 /tmp/grm-service-workspaces
cargo run -p grm-service-api --example local_workspace_client -- http://127.0.0.1:50051 demo-workspace
```

The checked service-backed client path uses binary local autocommit workspace
files by default. JSON remains available when a caller explicitly requests the
JSON durability format. The supported durability target is single-writer local
filesystem behavior for service-managed workspaces, not hosted durability or
multi-process writer coordination; see
[Local Durability Target Class](../docs/local-durability-target.md).

Within one service instance, handles opened for the same workspace file share
one live workspace. Requests run under the service lock, so clients see each
other's completed writes and use the same ID counters. Closing one handle does
not close the others; after the last handle closes, the next open reloads the
workspace from disk. In-memory workspaces and snapshot opens remain independent.
Run only one service writer for a workspace root; separate service processes or
direct local writers are not coordinated by this handle sharing.
