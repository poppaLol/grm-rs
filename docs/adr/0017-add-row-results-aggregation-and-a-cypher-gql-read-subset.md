# ADR 0017: Add Row Results And Aggregation To The Typed Query, Then Accept A Cypher/GQL Read Subset As Text

Status: Proposed (draft for the owner's review)

Date: 2026-12-27, revised 2026-12-28 and 2026-12-30 as step 1 was built, and
2027-01-01 as it reached the other surfaces and step 2 was built

## Context

A GRM query returns one thing per row: a node or an edge. A read is written as
`node.find` or `edge.find` with filters, traversal steps, an order and a
limit, and every surface (the CLI, Python, MCP, the Flight Deck gateway) maps
onto the same typed request.

That is enough to fetch records and too little to ask questions of them:

- **No row can hold two things.** "This session, the project it worked on, and
  the minutes on the link between them" needs three calls and a join in the
  client (GitHub #153).
- **Nothing can be added up.** There is no count over a filtered query, no
  sum, minimum or maximum, and no grouping. "Minutes per project for a week"
  means fetching every row and doing the arithmetic in the client, which for
  an agent means a language model adding numbers (#154).
- **A traversal does not say how it got there.** The service returns the
  record at the end of a path, not the path, so graph-shaped output works only
  against a local copy of a workspace (#155).
- **Filters are a flat list joined by "and".** There is no "or" and no "not",
  so "status does not contain completed" cannot be written.
- **The dialect is GRM's own.** People and language models already write
  Cypher; `via=out:DAY_HAS_SESSION:WorkSession` has to be taught each time
  (#158).

The missing capabilities are what `MATCH … RETURN` provides in Cypher. Cypher
is Neo4j's language, openCypher is its open specification, and GQL
(ISO/IEC 39075:2024) is the ISO standard that grew out of it. GRM already
writes Cypher outwards, to translate its typed query for the Neo4j backend. It
does not read it.

Three things already in place shape the decision:

- **The service takes typed requests, not text** (ADR 0002, ADR 0004), and
  stays strict about typed values, with typing done by the client through one
  shared core module (decided 2026-12-25 and 2026-12-26).
- **The query conformance corpus** runs the same queries through the engine,
  the service, the CLI, the gateway, MCP and Python and compares each against
  an independent evaluator. New query features can be held to it from their
  first day.
- **`docs/query-language-design.md`** has so far aimed to grow `node.find`
  "without jumping straight to a whole new DSL". This ADR changes that aim.

The owner's position, which this ADR adopts, is that GRM was not meant to have
a query language and should not come to depend on one. Query text is
interpreted: it is assembled at run time, evaluated by whatever receives it,
and so open to injection and to abuse in a way a typed request is not. A typed
query built in code is checked by the compiler and the schema, carries values
as values and never as text, and is far harder to bend to another purpose. The
order of preference is: build the query in code against the typed API; if text
must be used, pass every value as a parameter; never build query text by
joining strings.

## Decision

GRM gains the missing query capabilities **in the typed query first**, in a
fixed order. The typed query, reached from code or over gRPC, is the interface
that applications and system functions use. GRM then accepts a **read-only
subset of Cypher/GQL as text**, for people and agents exploring a workspace,
which maps onto the same typed query. The language is a way of writing a typed
query. It is never a second engine, and the service contract stays typed.

### 1. The typed query is the interface; text is for exploration

- **Everything the language can say, the typed API can say.** Each capability
  exists in the typed query before any text form of it exists, so no client
  ever needs query text to reach a feature.
- **Code uses the typed API.** Rust, Python and any other language build the
  query as data: in process against an embedded workspace, or as a gRPC
  request to the service. This is the documented and recommended way to use
  GRM from a program, and it is what GRM's own components use: the service,
  the gateway's snapshot and focus reads, MCP's structured tools and the
  Flight Deck's views all work through typed requests. The one place GRM
  writes query text itself is the translation of a typed query into Cypher
  for the Neo4j backend, which already follows the rule below: values travel
  as parameters and names are escaped.
- **Text is for exploration.** A person at the CLI or the Flight Deck, or an
  agent asking a one-off question, may write a query as text. It is a
  convenience at the edge, in the same position as CLI command text today.
- **Text is never the contract.** The service does not accept it
  (section 4), and it is parsed into the typed query before anything is
  checked, authorized or run.
- **Values are never spliced into text.** Where text is used, values are
  passed as parameters (`$name`), which are typed against the schema and
  carried as values. The documentation shows only that form, and a text query
  can do nothing a typed query cannot: it is read-only, it cannot call
  procedures or reach outside the workspace, and it is bounded like any other
  read.

### 2. Capability goes into the typed query, in this order

Each step is usable through the typed API on its own, before any text language
exists, and each is added to the conformance corpus and its evaluator as it
lands.

| Step | Adds | Unlocks |
|---|---|---|
| 1. Rows | A result row holds several columns. A column is a matched node, a matched edge, or one property of either, with an optional name. | Joins done by the service; the base for every later step. |
| 2. Aggregation | `count`, `count distinct`, `sum`, `min`, `max`, `avg` over the matched rows, grouped by the columns that are not aggregates. | Totals and counts without fetching every row. |
| 3. Conditions | "Or" and "not" in filters, with brackets, in place of a flat list joined by "and". | Exclusions and alternatives in one query. |
| 4. Paths | A column can be the matched path: its nodes and edges in order. | Graph-shaped output from the live service. |

The new capability is a separate typed request, `select`, named for what it
returns. Its result is always a list of named columns and a list of rows, even
when there is one column. A cell is a node, an edge, a typed scalar value, a
path, or null. `node.find` and `edge.find` keep their request and their result
shape exactly as they are, so existing clients are unaffected. A request is
never one shape or the other depending on what it asks for.

How step 1 behaves:

- **One row per matched path, not made distinct.** Two paths that produce the
  same cells produce two rows, as Cypher's `RETURN` does. The request has a
  `distinct` switch that drops repeated rows. This differs from a traversing
  find, which returns each end record once.
- **Positions have names.** The root is `root`. The edge and end node of step
  *n* are `edge`*n* and `end`*n*, and `edge` and `end` mean the last step, as
  they do in a find's filters. The caller may give any position its own alias,
  and the default names keep working beside it.
- **Filters apply at every position,** on the root and on the edge and end
  node of each step.
- **Ids and endpoints are columns too.** A column or an order term may name a
  record's id, and for an edge `from` and `to`, the ids of the nodes it joins.
  If a model declares a field called `from` or `to`, the declared field is the
  one returned.
- **Ordering.** Rows are ordered by a column or by a field of any position,
  returned or not. With `distinct`, every order term must be fixed by the
  row's own cells: a column, or a field of a position whose whole record is a
  column. Otherwise two paths that collapse into one row could disagree about
  where it sorts.
- **Nulls sort last ascending and first descending.** That is what a find
  already does for records that lack the order field, and what Cypher does.
- **On every surface it is the typed request that runs.** MCP, Python and the
  gateway take a select as structured arguments and nothing else: the request
  as data, with its filters written as the filter maps a find takes on those
  surfaces. They are used by programs and agents, which build a request and
  do not type one, so they take no command line and no query text. The CLI,
  where a person types, also takes a `select` command line, in the position
  `node.find` command text has: it is read into the typed request where it
  is typed, by the shared core, and its values are typed from the schema
  there. No surface sends text to the service. A
  select accepts typed values only, locally and on the service alike, so a
  surface types a value it holds as text before the request runs; a string
  compared with a field of another kind can therefore be refused only
  through the typed request itself.

How step 2 behaves. It is built for the in-memory engine and the gRPC
workspace service, with the Rust client; the CLI, Python, MCP and the Flight
Deck gateway cannot send an aggregate yet, and the Neo4j backend refuses
every select. The first seven points are choices this ADR had left open.

- **Aggregates are a list beside the columns.** The request gains one field,
  `aggregates`, and is otherwise unchanged, so a select without aggregates
  means what it meant. With aggregates, `columns` are what the paths are
  grouped by and may be empty. A row is the grouping cells, then one value
  per aggregate, in the order written: the two are not interleaved. An
  aggregate is a function from a closed list and the names of a position and
  a field. It is not an expression and holds no text.
- **Counting.** `count` with nothing named counts the matched paths.
  `count` of a field counts the paths that hold it, and of a whole node or
  edge it counts the paths. `count distinct` takes a field or a whole node
  or edge.
- **Nothing to aggregate.** With no grouping columns there is always exactly
  one row, also when nothing matched; with them, nothing matched is no rows.
  A `count` of nothing is 0 and a `sum` of nothing is the zero of the
  field's type, as in Cypher. `min`, `max` and `avg` of nothing are null.
- **`avg` takes `int` and `float` and returns a `float`.** It is refused for
  `decimal` and `duration`, whose mean a float cannot hold exactly. An exact
  mean of those types is not built. `min` and `max` take a field of any
  type. An id, and the `from` and `to` of an edge, count as `int` fields.
- **Totals do not depend on match order.** An `int` total is checked once,
  at the end: values that pass out of the range and back on the way are
  summed correctly. A `float` total adds its values in ascending order from
  `0.0`, is never negative zero, and is an error when it is not finite. For
  `min` and `max`, negative zero is below positive zero. `count distinct`
  counts them as one value, as `distinct` does.
- **Nothing is converted.** A function given a field of a type it does not
  take is refused from the request and the schema alone, before anything is
  matched. A stored value that is not of its field's declared type refuses
  the aggregate: it is neither converted nor skipped.
- **Order, and `distinct`.** An order term is a grouping column or an
  aggregate by its name, or a field fixed by a grouping column: the rule a
  `distinct` select already follows. With no order, groups come back in the
  order of their first matched path. `distinct` on an aggregated select
  changes nothing, since no two groups hold the same cells.
- **Bounds.** As the Bounds rule below says, an aggregate is bounded by the
  paths it reads. `offset` and `limit` count groups and never let an
  aggregated select stop matching early, so a limit is not a way under the
  bound. Since a group needs a path, the bound also limits the rows.
- **Errors over the service.** A refused aggregate, and a total outside its
  type's range, are `INVALID_ARGUMENT` with a message that names the
  aggregate. Over the path bound is `RESOURCE_EXHAUSTED`, as for any select.
- **Older services.** The field is an addition to the protobuf contract. A
  service built before it does not read it and would answer the plain
  select, so the Rust client checks that the answer has the aggregates'
  columns and reports "not supported" when it does not.

Rules that hold across the steps:

- **Missing values.** A field that is absent is null. A comparison with null
  does not match. Aggregates skip nulls, and `count` of a column counts the
  rows where it is not null.
- **Grouping.** Two rows are in the same group when `distinct` would treat
  their grouping cells as the same row. There is one rule for "the same", not
  two.
- **Typed values** (ADR 0013). An `int` sum that overflows is an error, never
  a wrapped number. A `decimal` sum is exact. Durations sum. `min` and `max`
  on dates, datetimes and bytes use the existing ordering. A sum over a field
  whose type cannot be added is an error that names the field and its type.
- **Permissions are unchanged.** A read is classified from the typed query,
  per traversal step and per model, as it is today. A projection or an
  aggregate over a model needs the same permission as reading that model.
- **Bounds.** The limit on returned rows does not bound a query's work. A
  `select` matches, filters and sorts every path before the limit applies, and
  an aggregate reads every matched row to produce a few. The work itself is
  therefore bounded:
  - **A `select` may match a bounded number of paths.** The bound holds at
    every step of the traversal, so a wide middle step is caught as well as a
    large result, and it is enforced while matching, so memory is bounded
    along with time. The default is 100,000 paths. A session can set it in
    code, and a service sets it for every request
    (`GRM_SERVICE_MAX_SELECT_PATHS`).
  - **Filters count.** A path that fails a filter is not counted, so
    narrowing a request is always a way under the bound.
  - **A limit with no order may stop early.** With a `limit` and neither an
    order nor `distinct`, the first rows in match order are the answer, so
    the match stops there and succeeds. With an order or `distinct` the whole
    match is needed, and a request over the bound fails.
  - **Reaching a bound fails the query.** The error names the bound, the step
    that reached it and how to narrow the request; over the service it is
    `RESOURCE_EXHAUSTED`. No rows are returned. Part of a result is never
    returned as if it were the result, and a total over part of the data is
    never returned as if it were complete.
  - **An aggregate** is bounded the same way, by the paths it may scan.
  - **A time limit** is intended and not yet built: nothing in the runtime or
    the service carries a deadline today.
  - **`node.find` is not bounded by this.** Giving it a cap would change what
    existing callers get, and is a separate decision.

### 3. A read-only text language that is a subset of Cypher and GQL

Once steps 1 to 3 exist, GRM can accept query text, for the exploratory use
section 1 describes.

- **Which language.** The common core of openCypher and GQL. Where the two
  spell something differently, GRM accepts the spelling valid in both, and
  where there is none it accepts the openCypher spelling and says so in the
  documented subset. The aim is that a query GRM accepts means the same in
  Neo4j.
- **Read only.** `MATCH`, `WHERE`, `RETURN` (with `AS` and `DISTINCT`),
  aggregation with Cypher's implicit grouping, `ORDER BY`, `SKIP`, `LIMIT`,
  and parameters (`$name`). Writes stay on the typed operations.
- **First version of the pattern.** One path: nodes with one model each,
  joined by links with one link model and a direction each, which is what a
  traversal can express today.
- **Values.** `date()`, `datetime()` and `duration()` produce GRM's typed
  values. A plain string compared with a field that is not a string is read
  as that field's type, by the rule the CLI, MCP and Python already share.
- **Anything else is refused by name.** A query that uses a construct outside
  the subset (`OPTIONAL MATCH`, `WITH`, several patterns, variable-length
  paths, `collect()`, any write clause) fails with an error that names the
  construct and says it is not supported. GRM never accepts a query and runs
  something slightly different. A language that looks like Cypher and
  silently differs is worse than none.
- **A documented subset.** One page lists what is accepted, with examples, and
  is checked against the parser's tests.

Example, the daily total by project that needs three calls and a client-side
join today:

```cypher
MATCH (d:Day {date: date('2026-12-26')})-[:DAY_HAS_SESSION]->(s:WorkSession)
      -[w:SESSION_WORKED_ON_PROJECT]->(p:Project)
RETURN p.name, sum(w.minutes) AS minutes
ORDER BY minutes DESC
```

### 4. Where the text is read

One parser, in the shared core, turns query text into the typed query, next to
the module that already types values for every client. The CLI, the Python
bindings, MCP and the Flight Deck gateway are all built on that core: they
parse the text, type its values against the schema, and send the typed
request. The service receives no query text, and its contract, permission
checks and audit records are untouched.

A client that is not built on the core, such as one written in another
language, uses the typed API. Whether the service should also offer a call
that accepts text is left open below.

### 5. `node.find` stays

`node.find` and `edge.find` remain, as shorthand, and map onto the same typed
query as before. They gain nothing new from this ADR: rows, aggregation and
conditions are written through the typed `select` request, or in the query
language if it is built. Nothing is retired.

The text that MCP's `grm_query` accepts today is CLI command text, and the
Python `Neo4jSession.execute_query` passes Cypher straight to Neo4j. Neither
is the portable language of this ADR, and both keep working as they do.

### 6. Backends

Each step is implemented for the in-memory engine, which is what the service
runs. The conformance corpus is the reference for what a query means.

A step does not wait for the Neo4j backend. Until the translation to Cypher is
written for a step, a `select` against Neo4j fails with an error that says the
backend does not support it. It never returns a partial or approximate answer.

## Consequences

Positive:

- Questions that need several calls and client-side arithmetic become one
  query, with the arithmetic done on typed values by the engine.
- Programs keep a typed, compiled path to every capability and never need
  query text. The interpreted form is confined to exploration, is read-only,
  and reaches the service only as a typed request, so there is no query
  string for an attacker to inject into.
- Agents and people exploring a workspace write a language they already know.
  Less of each agent session is spent learning GRM's dialect and working
  around it.
- Every surface gains the capability at once, because it lands in the typed
  query that all of them share.
- The service contract stays typed. Permissions and audit keep working from
  the parsed query, never from text.
- The Flight Deck gets what a query-first view needs: a result with named
  columns, and paths to draw.
- Bounded reads point clients away from loading a whole workspace because it
  is there. A client asks for what it means to show: a summary, one record
  and its neighbours, or the rows of a question. The Flight Deck's drawing
  budget is the same idea at the other end, and the two together are the
  basis for a view that starts from a question and not from a snapshot.
- Each step is useful alone. Stopping after step 2 still delivers totals
  through the typed API.

Negative:

- It is a large piece of work: a change to the engine's result type, the
  service protocol, four clients, the corpus and its evaluator, before any
  query text is parsed.
- GRM takes on a parser and a documented subset to maintain, and a promise
  that what it accepts means what Cypher means. Each construct added later
  carries that promise.
- A text language, once offered, invites use in programs, where a typed query
  belongs. A program that builds query text from untrusted input can be made
  to read more than it meant to, within what its principal may read. GRM can
  make the typed path the easy one and document the rule; it cannot stop a
  client from joining strings.
- A subset disappoints: people will paste Cypher that GRM refuses. The named
  error is the mitigation, not a cure.
- Two ways to write a read now exist, `node.find` and the query language, and
  documentation and help text must say which to reach for.
- Aggregation makes it possible to ask a small question that reads a whole
  workspace. The service needs a way to bound that work.

## Non-goals

- A query language as GRM's primary interface, or as the way programs and
  GRM's own components use it.
- Writes through query text (`CREATE`, `MERGE`, `SET`, `DELETE`).
- Full openCypher or GQL conformance.
- `OPTIONAL MATCH`, `WITH`, subqueries, several patterns in one `MATCH`,
  variable-length paths, and list values such as `collect()`. Each is a
  possible later step with its own decision; lists were deferred by ADR 0013.
- Query planning or new indexes for speed. Correct first; the existing
  explain and profile calls show the cost.
- Merging overlapping time intervals, which is application logic, not an
  aggregate.

## Open questions

1. **Should the service ever accept query text?** Parsing in the core serves
   every first-party client. A client in another language builds the typed
   request, which section 1 says is the right way for a program in any case.
   A service call that parsed text would put an interpreter on the service
   boundary. Proposed: no, and not only for the first version.
2. **Is the text language needed at all, and when?** Steps 1 to 4 of section 2
   deliver every capability through the typed API. The text language is the
   last piece and the only one that adds an interpreter. It can be decided
   again once the typed steps are in use: if agents and people manage well
   with typed calls and `node.find`, it need not be built.
3. **What do the other surfaces call it?** Settled: `select` everywhere. The
   CLI command is `select`, the MCP tool is `grm_select`, the Python method is
   `select` on `Session` and `ServiceSession`, and the gateway endpoint is
   `POST /api/workspaces/<ws>/select`. `grm_query` and `execute_query` keep
   their older meanings.
4. **How is "means the same as Cypher" checked?** The conformance corpus
   checks GRM against its own evaluator. Whether the openCypher test suite can
   be used for the accepted subset has not been looked at.
5. **Is 100,000 paths the right default, and should a time limit join it?**
   The default was set by measurement on one machine, where memory was the
   constraint at about 3.8 KB a path (375 MB at the bound). Sharing records
   between matched paths would lower that and allow a higher bound. A time
   limit needs a deadline carried through matching, sorting and projection.
6. **Does `count(*)` over a model with no filter use the existing summary
   counts,** or scan? As built it scans, under the path bound like any
   other aggregate, so counting a model with more records than the bound
   fails where the summary call answers. Using the summary counts for that
   one shape is still open.
7. **Should `avg` return an exact mean for `decimal` and `duration`?** As
   built it refuses both. An exact decimal mean needs a rule for how many
   digits a division keeps.

Settled since the first draft: how a query's work is bounded (section 2),
the name of the typed request (section 2), whether a step waits for Neo4j
(section 6), how nulls are ordered (section 2), and what the other surfaces
call a select (question 3).
