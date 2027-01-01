# grm-mcp

`grm-mcp` exposes a `grm-rs` runtime graph session as a local Model Context
Protocol server.

## Build

```bash
cargo build -p grm-mcp
```

## Client Configuration

For an MCP client such as Ollmcp, run the compiled binary over stdio:

```json
{
  "mcpServers": {
    "grm": {
      "command": "./target/debug/grm-mcp",
      "args": [
        "--import-json",
        "/path/to/graph.export.json"
      ]
    }
  }
}
```

Stdio is the default transport. You can make that explicit with:

```bash
grm-mcp --transport stdio
```

The server owns one in-memory `SessionState` per process. Use
`--autocommit-json <path>` or `--autocommit-bin <path>` if you want tool
mutations persisted after each write. Use `--export-json <path>` if you also
want a readable interchange graph file updated after successful mutations.

### Streamable HTTP Transport

For local controlled demos or local client integration, `grm-mcp` can serve MCP
Streamable HTTP:

```bash
grm-mcp \
  --transport http \
  --http-bind 127.0.0.1:8080 \
  --http-path /mcp
```

The default transport remains stdio. HTTP mode is an adapter transport for the
same MCP tools; it is not the canonical GRM service API. The typed gRPC
workspace service remains the service boundary for secured deployments.

The HTTP server validates inbound `Host` headers. Loopback hosts are allowed by
default. Add explicit local demo names when needed:

```bash
grm-mcp \
  --transport http \
  --http-bind 0.0.0.0:8080 \
  --http-path /mcp \
  --http-allowed-host grm-mcp-http \
  --http-allowed-host grm-mcp-http:8080
```

Only bind or publish HTTP MCP on trusted local interfaces for this demo slice.
The HTTP MCP adapter does not add browser authentication, OAuth, bearer-token
auth, hosted MCP security, production PKI lifecycle, multi-tenant isolation, or
public internet exposure.

For a read-only inspection endpoint, add `--read-only`:

```bash
grm-mcp \
  --read-only \
  --transport http \
  --http-bind 127.0.0.1:8080 \
  --http-path /mcp
```

Read-only mode removes mutation, raw-query, persistence, import/export, and
schema-checkpoint tools from `tools/list`; direct calls to those routes fail
before backend execution. It is an adapter safety boundary, not caller
authentication, TLS, or a replacement for service-side authorization.

### gRPC Workspace Service Mode

To route supported MCP tools through the GRM-owned gRPC workspace service over
the default stdio transport, run:

```bash
GRM_BACKEND=grpc \
GRM_SERVICE_ENDPOINT=http://127.0.0.1:50051 \
GRM_WORKSPACE_REF=mcp-demo \
GRM_SERVICE_WORKSPACE_MODE=create-or-open \
grm-mcp
```

The same backend can be used with Streamable HTTP:

```bash
GRM_BACKEND=grpc \
GRM_SERVICE_ENDPOINT=https://grm-secured:50051 \
GRM_WORKSPACE_REF=mcp-demo \
GRM_SERVICE_WORKSPACE_MODE=create-or-open \
GRM_SERVICE_TLS_CA_CERT=/certs/ca.pem \
GRM_SERVICE_TLS_DOMAIN_NAME=localhost \
GRM_SERVICE_TLS_CLIENT_CERT=/certs/mapped-client.pem \
GRM_SERVICE_TLS_CLIENT_KEY=/certs/mapped-client-key.pem \
grm-mcp --transport http --http-bind 127.0.0.1:8080 --http-path /mcp
```

`GRM_SERVICE_WORKSPACE_MODE` accepts `create`, `open`, or `create-or-open`.
Use exact `create` when an existing workspace should be an error, exact `open`
when startup should require a preexisting workspace, and `create-or-open` for
local demo stacks that intentionally retain workspace volumes across runs.

For a local TLS service, use an `https://` endpoint and set:

```bash
GRM_SERVICE_TLS_CA_CERT=/tmp/grm-tls/ca.crt
GRM_SERVICE_TLS_DOMAIN_NAME=localhost
GRM_SERVICE_TLS_CLIENT_CERT=/tmp/grm-tls/client.crt
GRM_SERVICE_TLS_CLIENT_KEY=/tmp/grm-tls/client.key
```

MCP service mode uses workspace-scoped `ExecuteWorkspace` for schema, node,
edge, traversal-capable `grm_node_find`, `grm_edge_find`, `grm_select`, batch,
`grm_explain`, and `grm_profile`. Direct unscoped service RPC families,
import/export, free-form query parity, RBAC, production certificate
lifecycle, hosted durability, and multi-writer coordination are not provided by
this MCP service path.

`grm://graph/summary` reads aggregate workspace totals and per-model counts in
one typed Summary request through `ExecuteWorkspace`, without downloading
entity records or properties. The JSON contains `nodes.total`, `nodes.by_model`,
`edges.total`, `edges.by_model`, and gRPC backend/workspace identity. Declared
empty models have zero counts. Service errors and incomplete count metadata
are returned as errors; older services are not emulated with per-model finds.

### Neo4j MCP Mode

To let agents write directly into a live Neo4j graph, run `grm-mcp` with:

```bash
GRM_BACKEND=neo4j
GRM_SCHEMA_TEMPLATE=project-memory-schema.json
NEO4J_URI=bolt://localhost:7687
NEO4J_USER=neo4j
NEO4J_PASSWORD=...
grm-mcp
```

`GRM_SCHEMA_TEMPLATE` is optional. When set, `grm-mcp` treats the path as a
local GRM JSON session file for Neo4j runtime schema memory. If the file exists,
the server recovers the session-local runtime schema from it. If the file is
missing, the server starts with an empty schema and creates a fresh local file.
Schema definitions made through `grm_schema_define_node`,
`grm_schema_define_edge`, or Neo4j-supported `grm_batch_write` schema ops are
appended to that local file as they are built. This does not create Neo4j nodes or
relationships, and it does not persist schema metadata into Neo4j.

Neo4j mode is intentionally narrow. It supports:

- `grm_schema_list`
- `grm_schema_checkpoint`
- `grm_batch_write` for `schema_define_node`, `schema_define_edge`,
  `node_create`, `node_update`, `edge_create`, and `edge_update`
- `grm_batch_destructive` for delete-bearing batches with `allow_deletes=true`
- compatibility `grm_batch` for `schema_define_node`, `schema_define_edge`,
  `node_create`, `node_update`, `node_delete`, `edge_create`, `edge_update`,
  and `edge_delete`
- `grm_schema_define_node`
- `grm_schema_define_edge`
- `grm_node_create`
- `grm_node_update`
- `grm_node_delete`
- `grm_edge_create`
- `grm_edge_update`
- `grm_edge_delete`
- simple `grm_node_find`
- simple `grm_edge_find`

Important: runtime schema metadata is session-local in this first slice. If you
restart `grm-mcp` without `GRM_SCHEMA_TEMPLATE`, the Neo4j graph data remains,
but agents must define or reconstruct the runtime schema again before finding or
extending typed data. `grm_schema_list` is still the first schema inspection
tool. Agents should also inspect `grm://backend/status`, which reports the
backend mode, runtime schema model count, whether the runtime schema is empty,
whether schema memory persistence is enabled, and whether schema memory was
recovered from an existing file. `grm://graph/summary` reports Neo4j node and
relationship counts for the current session-local runtime schema models. If the
schema is empty, ask whether to define a fresh schema or reconstruct one from
project docs before writing. If an existing local schema memory file is invalid
or inconsistent, startup fails loudly.

Agent/tool flow after startup:

1. Call `grm_schema_list`.
2. Read `grm://backend/status`.
3. Read `grm://graph/summary` for schema-aware Neo4j counts when the runtime
   schema has models.
4. If `schema_template_loaded` is `true`, the server recovered schema memory
   from the local file; treat the models returned by `grm_schema_list` as the
   current runtime schema and verify the intended write matches those fields and
   endpoints.
5. If `runtime_schema_empty` is `true`, define schema with
   `grm_schema_define_node`, `grm_schema_define_edge`, or a `grm_batch_write`
   containing `schema_define_node`/`schema_define_edge` ops. If
   `schema_template_persistence_enabled` is `true`, those schema definitions are
   persisted to the configured local file.
6. Only then write graph data with `grm_batch_write`, `grm_batch_destructive`
   for intentional deletes, compatibility `grm_batch`, `grm_node_create`,
   `grm_node_update`, `grm_node_delete`, `grm_edge_create`, `grm_edge_update`,
   or `grm_edge_delete`.
`grm_schema_checkpoint` is not part of startup or read-only orientation. Use it
only as an explicit maintenance action when the operator requests schema-memory
compaction or the append log is too large. It folds the schema-memory append log
into the `GRM_SCHEMA_TEMPLATE` base file, compacting only local runtime schema
memory without modifying Neo4j graph data.

For autonomous schema-design tasks, grant that permission in the task prompt
rather than relying on the conservative built-in help text. For example:

```text
You may design and define the GRM runtime schema for this Neo4j memory task.
First call grm_schema_list and inspect grm://backend/status. If the runtime
schema is empty or missing required models, choose a compact schema, define it
with grm_batch_write schema_define_node/schema_define_edge operations, then
create the requested graph data. Do not infer schema from Neo4j
labels/properties, and do not write anything until the runtime schema contains
the target models.
```

Graph durability comes from Neo4j, not the GRM WAL/autocommit layer. Neo4j mode
supports `grm://graph/summary` for schema-aware counts, but does not support
snapshots, import/export, autocommit, explain/profile, or traversal/query parity
yet. Unsupported tools and unsupported Neo4j batch operations return clear
not-supported errors.

## Startup Flags

```text
--load-json <path>
--load-bin <path>
--import-json <path>
--export-json <path>
--autocommit-json <path>
--autocommit-bin <path>
--read-only
--transport stdio|http
--http-bind <host:port>
--http-path <path>
--http-allowed-host <host-or-host:port>
```

## Example Tool Calls

Agents should start with `grm_help`, then inspect `grm://schema` or call
`grm_schema_list` before graph operations. If a GRM tool fails in a way the
agent cannot immediately fix, call `grm_tool_help` with the failed tool name
before retrying.

Get server guidance:

```json
{}
```

Get operation-specific recovery help:

```json
{
  "tool": "grm_node_create"
}
```

Find a user:

```json
{
  "model": "User",
  "filters": {
    "name": "Alice Jones"
  }
}
```

Select rows of several columns with `grm_select`: each post Alice authored
with the year on the link, in one call and with no join in the agent:

```json
{
  "model": "User",
  "filters": { "name": "Alice Jones" },
  "steps": [
    { "dir": "out", "link": "AUTHORED", "model": "Post", "edge_alias": "a", "end_alias": "p" }
  ],
  "columns": [
    { "var": "p", "field": "title" },
    { "var": "a", "field": "year", "name": "year" }
  ],
  "order": [{ "column": "year", "direction": "desc" }]
}
```

```json
{
  "columns": [
    { "name": "p.title", "kind": "value", "type": "string" },
    { "name": "year", "kind": "value", "type": "int" }
  ],
  "rows": [["Graph Notes", 2026]]
}
```

`grm_select` is the typed `select` request of ADR 0017. Its arguments are
data: it takes no query text, and in gRPC mode the service is sent the typed
request. A column is a whole node or edge (`{"var": "p"}`) or one field of it,
at a named position: `root`, `edge<n>`, `end<n>`, `edge` and `end` for the
last step, or an alias. There is one row per matched path unless `distinct`
is set, and a field a record does not hold is `null`. A select may match a
bounded number of paths and fails, with no rows, if it would match more.
`grm_tool_help` for `grm_select` lists every argument. It works in local and
gRPC modes and is available in read-only mode.

Run a CLI-compatible traversal query:

```json
{
  "command": "node.find User name=\"Alice Jones\" via=out:AUTHORED:Post"
}
```

Call `grm_explain` or `grm_profile` with the same command to get structured
plan data, row counts, and elapsed time:

```json
{
  "command": "node.find User name=\"Alice Jones\" via=out:AUTHORED:Post"
}
```

Export the current graph without writing a file:

```json
{
  "path": null
}
```

## Resources

```text
grm://docs/agent-guide
grm://docs/tool-help
grm://schema
grm://graph/export
grm://graph/summary
grm://docs/query-language
```

## Bulk Writes

Agents often create extracted graphs one entity at a time when only
single-operation tools are visible. Use `grm_batch_write` when applying more
than a few ordered schema, node, or edge create/update mutations:

```json
{
  "atomic": true,
  "allow_deletes": false,
  "response": "summary",
  "ops": [
    {
      "op": "node_create",
      "args": {
        "ref": "user:alice",
        "model": "User",
        "props": {
          "name": "Alice Jones"
        }
      }
    },
    {
      "op": "node_create",
      "args": {
        "ref": "post:hello",
        "model": "Post",
        "props": {
          "title": "Hello World"
        }
      }
    },
    {
      "op": "edge_create",
      "args": {
        "model": "AUTHORED",
        "from": "user:alice",
        "to": "post:hello",
        "props": {}
      }
    }
  ]
}
```

`grm_batch_write` applies operations in order. By default, batches are atomic and
return a compact summary grouped by operation and model. Use
`"response": "detailed"` when you need created or updated ids back. Node create
operations may provide a batch-local `ref`, and later edge create operations may
use either numeric ids or those earlier refs as endpoints. Refs must be unique
within a batch. `grm_batch_write` rejects delete operations before execution.
Use `grm_batch_destructive` with `allow_deletes=true` only when the intended
batch includes `node_delete` or `edge_delete`. `grm_batch` remains available as
the compatibility/general batch surface.

In Neo4j mode, `grm_batch_write`, `grm_batch_destructive`, and compatibility
`grm_batch` currently require `atomic=true`. They stage session-local schema
metadata and execute Neo4j graph mutations in one transaction, committing only
after every supported operation succeeds. They do not auto-create schema from
data writes; creating or finding a model that is not registered in the
session-local runtime schema fails with guidance to define schema first.

`grm_graph_patch` remains the planned declarative graph-shaped bulk write
surface.

## Modeling Guidance

Before defining schema, decide the graph's richness vs sparseness.

Use richer, more specific node and edge models when concepts have distinct
fields, constraints, relationship patterns, or query meaning. For example,
separate `Knife`, `Plate`, and `Fork` node models can make sense when each has
different fields or participates in different relationships. Separate `AUTHORED`,
`PURCHASED`, `LOCATEDIN`, and `DEPENDSON` edge models make sense when the
relationship semantics drive different traversals or properties.

Use sparser, broader node and edge models when instances share one shape and
differ mainly by property values. For example, a `Kitchenware` node model with a
`kind` property can be better than many tiny models if all items share the same
fields and relationships. A `RELATEDTO` edge with `kind`, `confidence`, and
`source` can be better than many loose edge models when the relationship meaning
is intentionally broad.

After choosing granularity, batch related schema definitions and data mutations
together. This keeps refs, validation, rollback, and compact summaries in one
operation.

See [MCP Batch And Graph Patch Requirements](../docs/mcp-batch-graph-patch-requirements.md).
