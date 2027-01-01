# Changelog

Notable changes to GRM, newest first. From 0.4.0 every piece of the project
carries the same version number: the Rust crates, the Python package, the
Docker images and the Flight Deck. See [Versioning](#versioning) at the end.

GRM is pre-1.0. A minor release (0.x.0) may change behaviour; this file says
where.

## Unreleased

### Added

- **Flight Deck: a Summary tab, where every workspace opens.** Connecting
  now reads the workspace's schema and counts and no records, and shows a
  written and counted overview: totals, records per model, each model's
  fields, which models link to which and how often, and whether the Data tab
  would be over the drawing budget. The same schema and counts always give the
  same page. The gateway serves it from `GET /api/workspaces/<ws>/summary`,
  which makes no find call. The Data tab is unchanged once opened, but its
  records are now loaded when it (or the Design tab) is first shown, not on
  connecting; the Schema tab needs no records at all.
- **Aggregation in `select`.** A select with `aggregates` groups its matched
  paths by its columns and returns one row per group, so "minutes and
  sessions per project" is one request and no client adds anything up (ADR
  0017, step 2). The functions are `count`, `count distinct`, `sum`, `min`,
  `max` and `avg`. Missing values are skipped. Totals are computed on typed
  values and do not depend on match order: an `int` sum outside the `int`
  range is an error and never a wrapped number, a `decimal` sum is exact, and
  a function given a field type it does not take is refused by name. An
  aggregate is bounded by the paths it reads (`max_select_paths`,
  `GRM_SERVICE_MAX_SELECT_PATHS`) whatever its `limit`. It is in the Rust
  API (`SelectRequest::aggregates`) and the gRPC service
  (`SelectRequest.aggregates`, field 11), an addition in both: a select
  without aggregates is unchanged. `GrpcWorkspaceClient::select` reports not
  supported against a service that predates it. The Neo4j backend still
  refuses every select.
- **`select` over the service and the Rust client.** `select` is the typed
  request that returns rows of several named columns for a traversal, so
  "each project's name with the minutes on the link that reaches it" is one
  request (ADR 0017, step 1). The gRPC service takes it as
  `RuntimeRequest.select` inside `ExecuteWorkspace`, and
  `GrpcWorkspaceClient::select` sends it and returns typed rows. It needs the
  permissions a find over the same models needs, and is audited as that read.
  The Neo4j backend refuses it as not supported.
- **`select` in the CLI.** `select [<alias>=]<RootModel> ... return=...`
  prints the rows of a select as a table, or as one JSON object per row with
  `format=jsonl`, in a local session and in service mode alike. The command
  line is read into the typed request in the CLI, and its filter values are
  typed from the schema there; the service is sent the typed request and no
  text. `session.help` and the CLI tutorial describe the terms.
- **MCP: `grm_select`.** A read-only tool that returns the rows of a select
  as `columns` and `rows`, in local mode and in gRPC mode. Its arguments are
  the typed request, with filters written as the filter maps `grm_node_find`
  takes; it accepts no query text. A filter value given as a plain string is
  typed from the field's declared type, as the find tools do. `grm_tool_help`
  describes the arguments, the result and the bound on matched paths.
- **Python: `Session.select` and `ServiceSession.select`.**
  `session.select(model, filters, steps=[...], columns=[...], order=[...])`
  returns `{"columns": [...], "rows": [[...], ...]}`. The arguments are the
  typed request as plain dicts and lists, with the filter maps `node_find`
  takes, Python's own typed values included; there is no query text. A whole
  node or edge in a row is the dict a find returns. Both sessions report the
  `select` capability, and the package ships the types (`SelectStep`,
  `SelectColumn`, `SelectOrder`, `SelectResult`).
- **Flight Deck gateway: a select endpoint.** `POST
  /api/workspaces/<ws>/select` takes the typed select as structured arguments
  (`{"select": {...}}`) and returns `columns` and `rows`. It takes no command
  line and no query text; a body that carries either is a 400. It is
  read-only, returns at most 5,000 rows unless told otherwise and never more
  than 25,000, and says when there are more. A select over the service's bound
  on matched paths is a 422 with the engine's message and no rows. No view of the Flight Deck uses it yet.
- The protobuf contract gains the select messages and one new arm in each of
  `RuntimeRequest` and `RuntimeResponse` (number 22). Nothing existing is
  renumbered or changed, so older clients keep working. A service older than
  this answers a select with `INVALID_ARGUMENT`; the Rust client reports that
  as not supported.
- **Python: `ServiceSession(mode="create-or-open")`.** It creates the
  workspace if it is missing and opens it if it is there, as `grm-mcp` already
  could, so a setup script can run more than once. It is a create request
  followed, only on `AlreadyExists`, by an open request; the service checks
  each as before and nothing different is written to the workspace's files.
  The Rust client has it as
  `GrpcWorkspaceClient::connect_create_or_open_with_format_and_tls`.
- **Python: native `datetime`, `date`, `Decimal`, `UUID` and `bytes`.**
  `Session` and `ServiceSession` take them wherever a property or a filter
  value is given and write them as the typed value GRM stores, in the
  canonical form the core requires: a datetime as the same instant in UTC, a
  Decimal as plain digits without trailing zeros. A naive datetime is refused
  with a `TypeError`, never assumed to be UTC or local time; so are a NaN or
  infinite Decimal and a `timedelta`. Reads still return tagged dicts. The
  README has a new "Typed Values" section, and `grm_rs.typing` gains
  `NativeTypedValue`, `PropertyInput` and `PropertyInputMap`; `FilterMap` and
  the `values` parameters now take them. `Neo4jSession` refuses the native
  values as not supported by that backend.
  **Behaviour change:** a `Decimal` was silently read as a `float`. In
  `Session` and `ServiceSession` it is now a `decimal`, so passing one for a
  `float` field is refused; convert it with `float(...)` first.

### Changed

- **Opening a workspace that does not exist answers `NOT_FOUND`.** The service
  said `INVALID_ARGUMENT: cannot load from file: failed to read binary session
  file`, which read as a damaged file. It now says `workspace '<ref>' does not
  exist; use create mode`, for every client. A workspace whose files exist but
  cannot be read keeps its earlier error. `WorkspaceServiceError` has a new
  variant, `WorkspaceNotFound`; code that matches every variant needs an arm.
- **A select is bounded by the paths it may match.** `offset` and `limit`
  bound the rows a select returns, but every path was matched, filtered and
  sorted first, so nothing bounded the work or the memory of a select over a
  large traversal. A select may now match at most `max_select_paths` paths:
  100,000 by default, set with `SessionState::set_max_select_paths` in Rust
  and with `GRM_SERVICE_MAX_SELECT_PATHS` or
  `ServiceSecurityConfig::with_max_select_paths` for the service. The bound
  holds at every step of the traversal and counts only paths that pass the
  filters so far. A select over it fails with the new
  `GrmError::LimitExceeded` (`RESOURCE_EXHAUSTED` over gRPC, audited with
  the reason `LimitExceeded`), naming the bound, its value, the step and how
  to narrow the request. It never returns part of a result. Matching stops
  at the first path over the bound.
- A select with a `limit`, no `order` and no `distinct` stops matching once
  it has the rows it returns, so it can look at the start of a traversal
  larger than the bound. Its rows are the ones it returned before.
- A select's filters are applied while its paths are matched and not
  afterwards. The rows are the same.
- `GrmError` has a new variant, `LimitExceeded`. Code that matches every
  variant needs an arm for it.
- Finds are not changed: no bound applies to them.
- **`distinct` in a select takes time in proportion to the rows.** It found
  repeated rows by comparing each row with every row already kept, which for
  200,000 rows of which half are different took about half a minute. It now
  finds them by hash. The rows returned and their order are unchanged, and
  so is what makes two rows the same: a node or an edge by id, a value by
  its stored form, null equal to null.
- **A refused typed value says why.** A tagged value (`{"$grm_type": ...,
  "value": ...}` from Python, MCP or another structured caller) is checked and
  never rewritten, and the error for one that is valid but not canonical read
  only `must be datetime`. It now shows both spellings: `field 't' for model
  'X' must be a canonical datetime: got "2026-10-08T07:58:00+01:00", expected
  "2026-10-08T06:58:00Z"`. A value that does not parse gives the parser's
  reason (`must be decimal: expected canonical finite decimal value, got
  '7.50'`), and one tagged as another type says so (`must be datetime, got
  date`). This applies to writes, filters and imports, for all six tagged
  types; which values are accepted is unchanged. Rust callers can build the
  same text with `value_kind_requirement`.
- **One mistake, one error, in a local session and against a service.** A
  find with two mistakes could report a different one in each CLI mode,
  because the service-mode CLI typed the values before the service looked at
  the fields. Every surface that types filter text now reports a bad value
  only when it is the first mistake the engine would report: the engine
  checks the root filters, then `end.`, then `edge.`, in the order given, so
  `node.find P nope=1 i=abc` says `unknown field 'nope' for model 'P'`
  everywhere. Two messages change so that each has one wording: a traversal
  filter without a traversal is `traversal filters require at least one
  traversal step` (the local session said `via= traversal`), likewise
  `return=root|end|edge is only supported with traversal steps`; and an
  unknown or ill-typed field of a link says `for link 'L'` on create and on a
  structured update, where it said `for relationship model 'L'`.
- **Command text: a quoted filter value is kept as a value.** Two things
  could not be asked in command text, because quotes were removed before a
  term was split. Now a quoted character is never part of an operator, so
  `name~">"` is "name contains `>`" and `label<"="` is "label less than `=`";
  and a quoted string may be empty, so `name~""` filters on the empty string.
  This is the existing quoting, with no new syntax, and it is the same in the
  CLI (both modes), the Flight Deck query bar and MCP `grm_explain` /
  `grm_profile`, which share the parser. A term with no quotes in it is read
  exactly as before, and `name~` with nothing after the operator is still
  refused. One reading changes: a term whose quoted value holds an operator
  ranked before its own, such as `name="a>b"`, was split inside the quotes
  (as the field `name=a`) and is now `name` equals `a>b`.

## 0.4.0

The previous release was Python package 0.3.0 (tag `grm-python-v0.3.0`). The
Rust crates were at 0.1.1 and the last versioned service image was
`grm-v0.2.0`; all of them move to 0.4.0 here.

### Changes that can break existing use

**CLI in service mode**

- Results print as the local CLI prints them. Default and table output for
  finds has a count line, the model's id-field name, the declared field order
  and no labels column. `model.list` and `link.list` print one table each.
  Write confirmations name the model and id. `format=jsonl` is unchanged.
- Commands are read as the local CLI reads them. Filter and written values are
  typed from the schema's field types, not guessed from their text, so `2026`
  for a string field stays a string and a date is sent as a date.
- A bare `model.define` or `link.define` (the wizard) is refused in service
  mode with the one-line form shown.
- Service errors print the engine's message, not the gRPC status and metadata.
- `session.explain` and `session.profile` reject `format=`.

**CLI in both modes**

- `node.update` and `edge.update` reject an attempt to set the id, the id
  field, or `from`/`to`. The local CLI used to ignore these silently.

**Query results**

- A traversing `node.find` with an `end.` or `edge.` filter now checks every
  path to a record, not only the first one found. Queries that lost rows
  return more.
- A range filter (`>`, `>=`, `<`, `<=`) on the starting model of a traversing
  `node.find` now works for every field type. For anything but an int or a
  float it used to return no rows without an error.
- Range filters and `order` on a `bytes` field compare byte values, not the
  base64 text.
- `0.0` and `-0.0` are one value in property index lookups.
- The Flight Deck gateway's query endpoint returns no rows for `limit=0`. It
  used to return one.

**Python bindings and MCP**

- A filter value given as a plain string for a field that is not a string is
  read as that field's type (`"2026-12-25"` for a date field, `"5"` for an
  int). It used to be refused. A string that does not fit the type is refused
  by the client with the field, its owner and the expected type. Values given
  already typed are checked as before, and writes are unchanged: a create or
  update still needs correctly typed values.

**Neo4j backend**

- Returned values keep information that used to be dropped: a time keeps its
  offset, a datetime in a named zone keeps the zone name, and a node or
  relationship inside a list or map keeps its id, labels or type and end
  points. A path is `{nodes, relationships}` in traversal order.
- Integers from -16 to -1 read as themselves; they used to read as 240 to
  255. A duration is an ISO-8601 string with months, days and seconds kept
  apart. A point is `{srid, x, y}` or `{srid, x, y, z}` instead of an error.
- A native query that returns one column which is not a node or relationship,
  such as `RETURN count(n)`, returns that value. It used to return an empty
  row.
- The backend builds against neo4rs 0.9 (a release candidate at the time of
  this release).
- Code that worked around any of the old values needs changing.

**Service**

- Traversal authorization follows the operation-family grants, as other
  operations do. Check a secured service's policy against the traversals its
  clients run.
- The security audit log keeps 50,000 records, 64 MiB and 30 days by default,
  where it kept 256 records. A request's audit records are made durable
  before its effect runs and again before its response; a power cut can lose
  the outcome records of the request in progress.

### Added

- **Storage format versions.** Workspace files can carry a format header.
  Today's headerless layout is format version 0, stays the default, and is
  read and written byte for byte as before. Version 1 is opt-in, through
  `grm workspace upgrade-format` or a create option on every surface, and is
  reached by a recorded migration with a verified backup. A local workspace is
  guarded by a lock file while it is open. See
  `docs/storage-format-versions.md`.
- **Idempotency keys.** A write sent to the service with an idempotency key is
  applied once, even when the request is sent again.
- **Security policy reload.** The service rereads its security policy on
  `SIGHUP`, without a restart.
- **Docker images for MCP and the CLI.** `lauriebart/grm-mcp` and
  `lauriebart/grm-cli` are published beside `lauriebart/grm`, for amd64 and
  arm64, with the same tags.
- **`grm-attest`.** A crate for session seals, with P-384 and ML-DSA hybrid
  signatures. It is not yet wired into the service.
- **Python.** `Neo4jSession.execute_query_rows`, and its async form, return
  the rows of a native query.
- **CLI.** `model.show` and `link.show` work in service mode. A binding is
  accepted wherever an id is, in both modes.
- **Flight Deck.** A 3D graph view with model boxes, workstream grouping and
  status floors; ordered bands in 2D and 3D; a focus view that shows one
  record's tree, backed by a bounded read-only gateway endpoint; a refresh
  button; workspace totals and query completeness; hideable query and
  connection bars; a 2D fallback where WebGL is missing.
- **Tests.** A query conformance corpus runs the same queries through the
  core, the service, the CLI, the gateway, MCP and the Python bindings. The
  Neo4j tests run in CI.

### Fixed

- A workspace stays available when only its checkpoint fails, is reloaded
  after a failed autocommit save, and drops unsaved changes after a failed
  local autocommit save.
- Clients can reconnect after a secured service restarts, and client handles
  share one live workspace state.
- The security audit store opens when its records are out of order, appends
  in id order, and waits for the disk twice per request instead of about 35
  times. Batch audit classification is bounded and no longer repeated.
- The CLI in service mode can define and write `date`, `datetime`, `decimal`,
  `duration`, `uuid` and `bytes` fields, and filter on fields that are not
  strings.
- `format=graph` draws every matched path of a traversal.
- MCP in Neo4j mode defines a model only once its schema save succeeds.
- MCP `grm_explain` and `grm_profile` in gRPC mode, and the Flight Deck
  gateway's query endpoint, accept filters on fields that are not strings.
- Parent directory sync is skipped on Windows, where it is not supported.
- Flight Deck: vite 7.3.8.

## Versioning

- One version number covers the Rust crates, the Python package, the Docker
  images and the Flight Deck. A release bumps all of them together.
- Tags: `grm-vX.Y.Z` publishes the Docker images with the tag `X.Y.Z`;
  `grm-python-vX.Y.Z` names the Python release.
- Every commit on `main` also publishes Docker images tagged `sha-<commit>`.
- The storage format version of a workspace is separate from the release
  version and changes only by a recorded migration.
