# grm-rs Python bindings

This crate packages a first-pass Python API for the `grm-rs` runtime session surface.
It includes embedded `Session`, service-backed `ServiceSession`, and direct
`Neo4jSession` implementations of a portable synchronous `GraphSession` core.

The Python package is an early public release. Its API and supported backend
capabilities may change between early versions, but it is published for public
evaluation, tutorials, and early application development.

Install the latest published release from PyPI:

```bash
python -m pip install grm-rs
```

Pin a published release when reproducibility matters:

```bash
python -m pip install grm-rs==0.4.0
```

The distribution package is named `grm-rs`; the import package is `grm_rs`.

## Build

```bash
cd grm-python
maturin develop
```

Build a shareable wheel from the repository root:

```bash
python -m pip install maturin
maturin build --manifest-path grm-python/Cargo.toml --release --out dist
```

See [`../docs/python-package-distribution.md`](../docs/python-package-distribution.md)
for local builds and release details.

## Example

```python
from grm_rs import GraphId, GraphSession, Session


def add_user(session: GraphSession, name: str) -> GraphId:
    return session.node_create("User", {"name": name})["id"]

session = Session()
session.model_create(
    "User",
    "userId",
    [
        {"name": "name", "type": "string", "required": True},
        {"name": "age", "type": "int", "required": False},
    ],
)
session.model_create(
    "Post",
    "postId",
    [
        {"name": "title", "type": "string", "required": True},
    ],
)
session.link_create(
    "AUTHORED",
    "User",
    "Post",
    "authoredId",
    [
        {"name": "year", "type": "int", "required": True},
    ],
)

alice = session.node_create("User", {"name": "Alice", "age": 42})
post = session.node_create("Post", {"title": "Hello"})
edge = session.edge_create("AUTHORED", alice["id"], post["id"], {"year": 2024})
users = session.node_find("User", {"name": "Alice"})
```

The same `add_user` function accepts `Session`, `ServiceSession`, or
`Neo4jSession`; applications do not need to redeclare the session API.

## Portable Store Injection

Application stores can depend on `GraphSession` and receive either backend:

```python
from grm_rs import GraphSession, Neo4jSession, ServiceSession


class UserStore:
    def __init__(self, graph: GraphSession) -> None:
        self.graph = graph

    def find_named(self, name: str):
        return self.graph.node_find("User", {"name": name})


graph: GraphSession
if use_neo4j:
    graph = Neo4jSession(uri=uri, user=user, password=password)
else:
    graph = ServiceSession(endpoint=endpoint, workspace_ref="demo", mode="open")

users = UserStore(graph).find_named("Ada")
```

The portable core has compatible schema inspection, CRUD/find, and atomic
batch semantics. `GraphId` is opaque application-facing identity: code may pass
returned IDs back to the same graph session, but must not assume physical ID
preservation when moving data between backends.

| Capability | Portable `GraphSession` | Workspace only | Neo4j native |
| --- | --- | --- | --- |
| Schema define/list | yes | yes | yes, GRM-owned session metadata |
| Node/edge CRUD and simple find | yes | yes | yes |
| Atomic batch writes | yes | yes | yes, one Neo4j transaction |
| Non-atomic batch writes | no | yes | no |
| Traversal-shaped `node_find` | no | yes | no |
| `select`: rows of several columns | no | yes | no |
| Explain/profile, indexes, import/export | no | yes | no |
| Native Cypher via `execute_query` and `execute_query_rows` | no | no | yes |

`execute_query` returns the number of rows. `execute_query_rows` returns the
rows, each a list of the row's values: a scalar result such as `count(n)` as
its Python value, a node or relationship as the same dict the other session
methods return. A native temporal value is its ISO-8601 string, a duration
included (`P1DT2H`, `-PT1.5S`), and a point is a dict of `srid`, `x`, `y` and,
in three dimensions, `z`. A row has one value today; a query that returns several columns,
none of them named `n` or `r`, gives rows with no values.

Use `session.capabilities()` for lightweight discovery. The stable capability
names currently include `graph`, `atomic_batch`, `non_atomic_batch`,
`workspace`, `traversal`, `select`, `explain_profile`, `persistence`, and
`neo4j_native_query`; applications should test membership rather than assume
every session has optional methods.

Traversal queries mirror CLI `node.find ... via=...` semantics with structured
Python inputs:

```python
posts = session.node_find(
    "User",
    {"name": "Alice"},
    via=[
        {"dir": "out", "link": "AUTHORED", "model": "Post"},
    ],
)

authored_edges = session.node_find(
    "User",
    {"name": "Alice"},
    via=[
        {"dir": "out", "link": "AUTHORED", "model": "Post"},
    ],
    end_filters={"title": "Hello"},
    edge_filters={"year": 2024},
    return_="edge",
)
```

A filter value is the field's own Python type, a tagged value, or a `str`. A
`str` is read as the declared type of the field, by the rule the CLI applies to
command text, so these find the same rows on a `date` field and an `int` field:

```python
session.node_find("WorkSession", {"date": "2026-10-08", "minutes>=": "30"})
session.node_find(
    "WorkSession",
    {"date": {"$grm_type": "date", "value": "2026-10-08"}, "minutes>=": 30},
)
```

A `str` for a `string` field stays a string, whatever it looks like. A
`datetime` given as a `str` needs an explicit offset and is compared as that
instant (`"2026-12-20T10:00:00+01:00"` is `2026-12-20T09:00:00Z`). A `str` that
does not fit the field raises `GrmError` naming the field and the type it must
be. This applies to `filters`, `end_filters` and `edge_filters` of `node_find`,
`explain_node_find` and `profile_node_find`, and to `edge_find`, on `Session`
and `ServiceSession`; values given to create and update calls are not converted.

`select` returns rows of several columns for every path a traversal matches,
so a join is one call. A find returns one node or one edge per row; this
returns the name of each project a session worked on together with the
minutes on the link that reaches it, most minutes first:

```python
result = session.select(
    "WorkSession",
    {"date": "2026-10-08"},
    steps=[
        {"dir": "out", "link": "WORKED_ON", "model": "Project",
         "edge_alias": "w", "end_alias": "p"},
    ],
    columns=[
        {"var": "p", "field": "name"},
        {"var": "w", "field": "minutes", "name": "minutes"},
    ],
    order=[{"column": "minutes", "direction": "desc"}],
)
assert result == {
    "columns": [
        {"name": "p.name", "kind": "value", "type": "string"},
        {"name": "minutes", "kind": "value", "type": "int"},
    ],
    "rows": [["grm-rs", 90], ["flight-deck", 45]],
}
```

- Every position of the traversal has a name: `root`, then `edge1` and `end1`
  for the first step, `edge2` and `end2` for the second, and `edge` and `end`
  for the last step. `alias=` names the root, and `edge_alias` and `end_alias`
  on a step name its edge and end node, beside those names.
- The second argument is the filters on the root. Each step takes its own
  `edge_filters` and `end_filters`. They are keyed and typed as `node_find`
  filters are, plain `str` values included.
- A column is the whole node or edge at `var` (`{"var": "p"}`), which comes
  back as the dict a find returns, or one `field` of it. An id is a field
  (`"id"`), and so are `"from"` and `"to"` on an edge. `name` names the column;
  left out, it is `var` or `var.field`.
- An `order` term is `{"column": name}` for a column of the result, or
  `{"var": ..., "field": ...}` for a field of any position, returned or not.
  Missing values sort last ascending and first descending.
- There is one row per matched path, so the same values can come back more
  than once; `distinct=True` drops repeated rows. `limit`, `offset` and `id`
  (one root) narrow the result. A field a record does not hold is `None`.

`select` is the typed request of ADR 0017: its arguments are data, it takes no
query text, and a `ServiceSession` sends the service the typed request. A
select may match a bounded number of paths (100,000 unless the service sets
another bound) and raises `GrmError`, returning no rows, if it would match
more. `Session` and `ServiceSession` have it; `Neo4jSession.select` raises
`GrmError` saying the backend does not support it.

Explain and profile use the same query arguments and return structured plan
data:

```python
plan = session.explain_node_find(
    "User",
    {"name": "Alice"},
    via=[{"dir": "out", "link": "AUTHORED", "model": "Post"}],
)

profile = session.profile_edge_find("AUTHORED", {"from": alice["id"]})
assert profile["result_rows"] >= 0

indexes = session.indexes()
assert indexes["indexes"][0]["kind"] == "system"
```

Index catalog entries describe GRM-maintained derived acceleration structures
such as node-label, exact node-property, relationship-type, and adjacency
indexes. They are not user-defined indexes, and their contents are not durable
source-of-truth data.

Batch operations share the same runtime semantics as MCP `grm_batch`, including
atomic rollback, indexed errors, batch-local refs, and one autocommit snapshot
after successful applied operations:

```python
result = session.batch(
    [
        {"op": "node_create", "args": {"model": "User", "props": {"name": "Bob"}, "ref": "bob"}},
        {"op": "node_create", "args": {"model": "Post", "props": {"title": "Hello"}, "ref": "post"}},
        {
            "op": "edge_create",
            "args": {"model": "AUTHORED", "from": "bob", "to": "post", "props": {"year": 2026}},
        },
    ],
    response="detailed",
)
```

The portable `GraphSession.batch()` contract is atomic-only and therefore has
no `atomic` argument. For Neo4j it stages GRM schema changes, executes all graph
writes in one backend transaction, and installs staged schema only after
commit. A failed operation rolls back graph writes and discards staged schema.
Workspace sessions additionally implement `WorkspaceBatchCapability`, whose
`atomic=False` mode is intentionally outside the portable contract.

Use `save_json` / `load_json` or `save_binary` / `load_binary` for local
workspace snapshots. Use `export_json`, `export_dict`, and `import_json` for
portable `grm.interchange` graph files; `import_json` currently imports into an
empty session only.

## Typed Values

A field is declared with one of ten types. Four are Python's plain values:
`string` (`str`), `int` (`int`), `float` (`float`) and `bool` (`bool`). The
other six are *typed values*: `bytes`, `decimal`, `date`, `datetime`,
`duration` and `uuid`.

GRM stores a typed value as its type and one canonical text, and a read always
returns it as a tagged dict of exactly that:

```python
{"$grm_type": "datetime", "value": "2026-10-08T06:58:00Z"}
```

### Writing and filtering

`Session` and `ServiceSession` take Python's own value wherever a property or
a filter value is given, in `node_create`, `node_update`, `edge_create`,
`edge_update`, `node_find`, `edge_find`, the explain and profile calls and
`batch`:

| Field type | Python value | Stored text |
| --- | --- | --- |
| `datetime` | `datetime.datetime` with a timezone | the same instant in UTC, `Z` suffix, only the fractional digits that are not trailing zeros |
| `date` | `datetime.date` | `YYYY-MM-DD` |
| `decimal` | `decimal.Decimal`, finite | plain digits: no exponent, no trailing zeros, no sign on zero |
| `uuid` | `uuid.UUID` | lower-case, hyphenated |
| `bytes` | `bytes` | standard base64 with padding |
| `duration` | none: use the tagged dict | seconds, as `PT90S` or `-PT1.5S` |

```python
import datetime as dt
from decimal import Decimal
from grm_rs import Session

session = Session()
session.model_create(
    "Reading",
    "readingId",
    [
        {"name": "at", "type": "datetime", "required": True},
        {"name": "amount", "type": "decimal", "required": True},
    ],
)
reading = session.node_create(
    "Reading",
    {
        # 07:58 at +01:00 is stored as the instant 06:58 UTC.
        "at": dt.datetime(2026, 10, 8, 7, 58, tzinfo=dt.timezone(dt.timedelta(hours=1))),
        "amount": Decimal("7.50"),
    },
)
assert reading["props"] == {
    "at": {"$grm_type": "datetime", "value": "2026-10-08T06:58:00Z"},
    "amount": {"$grm_type": "decimal", "value": "7.5"},
}
since = dt.datetime(2026, 10, 1, tzinfo=dt.timezone.utc)
assert session.node_find("Reading", {"at>=": since, "amount<": Decimal("8")}) == [reading]
```

The conversion is exact and guesses nothing:

- **A datetime must have a timezone.** An aware datetime (one whose
  `utcoffset()` is not `None`) is converted to UTC; the offset it was written
  with is not kept. A naive datetime names no instant, so it is refused with a
  `TypeError` and never assumed to be UTC or local time. Use
  `value.replace(tzinfo=datetime.timezone.utc)` if it is already in UTC, or
  `value.astimezone()` if it is in the machine's local time.
- **A Decimal keeps its number, not its written precision.** `Decimal("7.50")`
  and `Decimal("7.5")` are the same stored value, `7.5`. `NaN` and `Infinity`
  are refused with a `TypeError`.
- **A native value is already typed.** It is never re-read as another type: a
  `Decimal` given for a `float` field, or a `date` for a `string` field, is
  refused. (Before native values were accepted, a `Decimal` was silently read
  as a `float`.)
- `datetime.timedelta` and `datetime.time` are refused; write a duration as
  its tagged dict.

### Tagged dicts

A tagged dict is accepted wherever a native value is, and is the only form for
`duration`. It must already be in canonical form: the structured surfaces
check a tagged value and never rewrite it, so
`{"$grm_type": "datetime", "value": "2026-10-08T07:58:00+01:00"}` and a
decimal `"7.50"` are refused. Prefer the native value, which is always written
canonically. What a read returns can be passed back unchanged.

A plain `str` is different again. In a **filter** it is the text of the value
and is read as the field's declared type, by the rule the CLI and MCP share,
so `{"day": "2026-10-08"}` finds a `date`. In a **write** a typed field takes a
native value or a tagged dict, not a `str`.

### Reading

Reads return tagged dicts, not native values. To get Python values back:

```python
import base64, datetime as dt, uuid
from decimal import Decimal

at = dt.datetime.fromisoformat(reading["props"]["at"]["value"].replace("Z", "+00:00"))
amount = Decimal(reading["props"]["amount"]["value"])
# date: dt.date.fromisoformat(v); uuid: uuid.UUID(v); bytes: base64.b64decode(v)
```

`datetime.fromisoformat` reads every stored datetime from Python 3.11 on. On
3.9 and 3.10 it takes only three or six fractional digits, so parse the text
another way there. A stored datetime can carry up to nine fractional digits
(written by another client); Python's `datetime` keeps six.

The type aliases are in `grm_rs.typing`: `PropertyMap` is what a read returns,
`PropertyInputMap` and `FilterMap` are what a write or a filter takes.
`Neo4jSession` does not take native typed values: it refuses `datetime`,
`date`, `UUID` and `bytes` as not supported by that backend.

## Service-Backed Session

`ServiceSession` routes supported operations through the gRPC workspace service
using workspace-scoped `ExecuteWorkspace`. The supported subset is schema
define/list, node and edge create/update/delete/find, traversal-capable
`node_find` for node/root/end/edge results, batch, and reopen by constructing another
`ServiceSession` with `mode="open"` and the same `workspace_ref`.

```python
from grm_rs import ServiceSession

session = ServiceSession(
    endpoint="http://127.0.0.1:50051",
    workspace_ref="python-demo",
    mode="create",
)
session.model_create("User", "userId", [{"name": "name", "type": "string", "required": True}])
ada = session.node_create("User", {"name": "Ada"})
assert session.node_find("User", {"id": ada["id"]})[0]["props"]["name"] == "Ada"

reopened = ServiceSession(
    endpoint="http://127.0.0.1:50051",
    workspace_ref="python-demo",
    mode="open",
)
assert len(reopened.node_find("User", {"name": "Ada"})) == 1
```

`mode` says what the workspace must be when the session connects:

| `mode` | The workspace | Otherwise |
| --- | --- | --- |
| `"open"` (default) | must exist | `GrmError` with gRPC status `NotFound`: `workspace '<ref>' does not exist; use create mode` |
| `"create"` | must not exist | `GrmError` with gRPC status `AlreadyExists`: `workspace '<ref>' already exists; use open mode` |
| `"create-or-open"` | is created if it is missing, opened if it is there | |

`"create-or-open"` suits a setup script that may run more than once. It sends
the create request and, only when the service answers `AlreadyExists`, the open
request, so it needs the permission to create a workspace even when the
workspace already exists; any other answer to the create is raised as it is. It
creates at storage format version 0 and refuses another `format_version`.

A workspace whose files exist but cannot be read is not reported as
`NotFound`: it keeps the error that names what went wrong.

For a local TLS service, use an `https://` endpoint and either pass trust
material explicitly:

```python
session = ServiceSession(
    endpoint="https://127.0.0.1:50051",
    workspace_ref="python-demo",
    mode="create",
    tls_ca_cert="/tmp/grm-tls/ca.crt",
    tls_domain_name="localhost",
    tls_client_cert="/tmp/grm-tls/client.crt",
    tls_client_key="/tmp/grm-tls/client.key",
)
```

or set `GRM_SERVICE_TLS_CA_CERT`, `GRM_SERVICE_TLS_DOMAIN_NAME`,
`GRM_SERVICE_TLS_CLIENT_CERT`, and `GRM_SERVICE_TLS_CLIENT_KEY` in the
environment before constructing `ServiceSession`. Client certificate/key
parameters are paired and are required when the server enforces mutual TLS.

Service workspaces use binary persistence by default. Pass
`workspace_format="json"` explicitly when you need JSON workspace files. The
Python service path supports typed traversal-capable `node_find`, `select`,
`explain_node_find`, and `profile_node_find` through workspace-scoped service
requests. Direct unscoped service RPCs, free-form query parity, import/export,
hosted durability, RBAC, production certificate lifecycle, and multi-writer
coordination are not provided by this Python service path.
