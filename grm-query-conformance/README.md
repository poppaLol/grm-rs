# grm-query-conformance

A dev-only kit for finding `node.find` query bugs systematically. It is not
published and no published crate depends on it.

It holds four things:

- **A fixed reference graph** (`src/graph.rs`): 25 nodes and 42 edges with
  awkward shapes. Every node and edge has a unique `key`, so answers can be
  compared across backends whose internal ids differ. `expected/graph.json`
  is the same graph as a file.
- **A reference evaluator** (`src/evaluator.rs`): a naive `node.find` that
  shares no code with the engine. It is the statement of the right answer.
- **A generated corpus** (`src/corpus.rs`): about a thousand queries, each
  with a stable id and a CLI-style description that is also its reproduction.
- **Checks**: the engine against the evaluator (`tests/conformance.rs`), and
  properties that need no reference (`tests/properties.rs`).

`tests/evaluator_rules.rs` checks the evaluator itself against answers worked
out by hand.

The engine under test is the in-memory engine through the structured
`node.find` path (`src/engine.rs`). The same corpus then runs through every
surface that translates its own input into that request; see
[The other surfaces](#the-other-surfaces).

## Run it

```sh
cargo test -p grm-query-conformance
```

The suites of the other surfaces live with the binaries they drive and run
with `cargo test --workspace`, except the Python one, which is a script.

## The rules the evaluator encodes

Order of operations: enumerate every path for the `via` steps, filter whole
paths (root, edge and end filters), project to the returned entity (root, end
or final edge), dedupe by entity, stable sort, then offset, then limit.

- Filters run before dedupe.
- A missing field fails every operator, including `!=`.
- Missing values sort last ascending and first descending.
- A relationship may repeat across hops.
- Direction `both` yields a self-loop once.
- `limit=0` returns nothing.
- A filter value whose kind differs from the field's kind is an error, never
  a coercion.

Two things are not decided and are kept out of the pass/fail corpus: contains
(`~`) on a non-string field, and coercion of whole numbers to float fields or
plain strings to date fields. `expected/undecided.json` records what the
engine does today for a few such queries. It is a record, not a verdict.

The record is of the engine, which takes typed values only. The structured
clients (the MCP find tools and the Python bindings) do read a filter value
given as a plain string as the declared type of its field, by the rule command
text follows, before the engine or the service sees it; that is tested per
surface in `grm-mcp/tests/structured_filter_typing.rs` and
`tests/python_filter_typing.py`, not here.

Rows are compared by `key`. An ordered query is held to its order, except
that rows the `order` cannot tell apart may come back in any order. An
unordered query is compared as a set. `src/compare.rs` has the details.

## Select

`select` is the typed request that returns rows of several columns (ADR 0017
step 1). It has the same kit beside the find one, under `src/select/`: a
neutral query form (`query.rs`), an independent evaluator (`evaluator.rs`), a
generated corpus of about 850 cases (`corpus.rs`), a judge (`compare.rs`) and
a checked-in answers file, `expected/select_answers.json`.
`tests/select_evaluator_rules.rs` checks the evaluator against answers worked
out by hand, and `tests/select_conformance.rs` runs the corpus.

The rules the select evaluator encodes:

Order of operations: enumerate every path, filter whole paths (the root's
filters and every step's edge and end filters), stable sort the paths,
project each to a row, drop repeated rows when `distinct` is set, then offset,
then limit.

- One row per path. Nothing is deduplicated unless `distinct` is set.
- A field a record does not hold is a null cell.
- Nulls sort last ascending and first descending, as a find sorts records
  that lack the order field.
- The root is `root`; step *n* has the edge `edge<n>` and the end `end<n>`;
  `edge` and `end` are the last step. A position may also have an alias,
  which may not be a default name or be used twice.
- A column or an order term names a declared field, the record's id (`id` or
  the model's id field), or for an edge `from` and `to`. A declared field
  wins over those names.
- An order term is a column of the result or a field of any position. With
  `distinct` it must be fixed by the row: a column, or a field of a position
  whose whole node or edge is a column.
- The filter rules, `both` and self-loops are the find evaluator's.

Rows are compared as a bag, not a set: a row a select returns three times
must come back three times. An id means nothing outside its backend, so an id
cell is compared as the `key` of the record it identifies, and ids are taken
to ascend in the order the graph lists its records, which is the order they
are created in.

The engine suites are `select` (engine against evaluator), `select-pages`
(pages laid end to end are the unpaged result) and `select-find` (a distinct
select of one whole node or edge returns the records the find returns).

The gRPC workspace service runs the whole select corpus too: the suite
`grpc-select` in `tests/service_grpc.rs` sends each case as a typed protobuf
`SelectRequest` through the Rust client and judges the typed rows that come
back.

The service-mode CLI runs it as well, as `select` command text: the suite
`cli-service-select` in `grm-cli/tests/conformance_corpus.rs`. The CLI reads
the text into the typed request and types its filter values from the schema,
so a case whose point is a string compared with a field of another kind
cannot be written there; those cases are listed in `not_expressible.json`
under `string-typed-from-schema`.

MCP runs it through `grm_select` as structured arguments, in local mode and
in gRPC mode: the suites `mcp-local-select` and `mcp-grpc-select` in
`grm-mcp/tests/conformance_corpus.rs`. A plain string is typed from the
schema there too, so the same cases are not expressible.

Python runs it through `Session.select` and `ServiceSession.select`: the
suites `python-embedded-select` and `python-service-select` in
`tests/python_conformance_corpus.py`, which reads
`expected/select_answers.json` and judges rows as `src/select/compare.rs`
does.

The gateway runs it through its select endpoint, which takes structured
arguments only: the suite `gateway-select` in
`grm-flight-deck-gateway/tests/conformance_corpus.rs`.

Which surfaces run select cases is decided in one place: `SELECT_SURFACES` in
`src/surface.rs`. Every surface is on it now. A surface added later that
cannot send a select stays off the list, and its suites then run no select
cases and need no known-failure or not-expressible entries for them.

## Aggregated select

A select with aggregates groups its matched paths and returns one row per
group (ADR 0017 step 2). It uses the select kit: the neutral form gains
`aggregates` (left out of the JSON of a plain select, so the plain corpus and
its ids are untouched), and the same evaluator and judge handle it. It has a
corpus of its own, about 1,090 cases in `src/select/aggregate_corpus.rs`, and
its own answers file, `expected/select_aggregate_answers.json`.
`tests/select_aggregate_evaluator_rules.rs` checks the evaluator against
answers worked out by hand, and `tests/select_aggregate_conformance.rs` runs
the corpus.

The rules the evaluator encodes, after the paths are enumerated and filtered:

- Two paths are in one group when their cells for the grouping columns are
  the same row, by the rule `distinct` uses. The paths that lack a grouping
  field form a group. With no grouping columns there is one group and one
  row, also when nothing matched; with them, nothing matched is no rows.
- A row is the grouping cells, then the aggregates in the order written.
- Every function skips nulls. `count` of nothing to read counts paths.
  `count distinct` counts different cells.
- `sum` takes int, float, decimal and duration, and `avg` int and float;
  any other kind is refused. The sum of no values is the zero of the kind,
  and `avg`, `min` and `max` of none are null.
- An int total is exact, and refused when outside the int range; a running
  total that leaves the range and returns is not. Decimal and duration
  totals are exact. A float total adds in ascending order from `0.0`, so it
  is the same for every path order, and is refused when not finite.
- `min` and `max` use the order an order term uses, with `-0.0` below `0.0`.
  Over ids they rank as an order term ranks ids. The total of ids is a
  backend's own number: undecided, and not in the corpus.
- An order term is a grouping column or an aggregate by name, or a field
  fixed by a grouping column. Offset and limit count groups.

The engine suites are `select-aggregate` (engine against evaluator) and
`select-aggregate-rows` (the groups are the rows of the distinct select of
the grouping columns, their counts add up to the rows of the plain select,
and a page holds rows of the unpaged result). The gRPC workspace service
runs the whole aggregate corpus as `grpc-select-aggregate`.

Which other surfaces run aggregate cases is decided by `AGGREGATE_SURFACES`
in `src/surface.rs`, a list of its own because a surface may send a plain
select before it can send an aggregate. Today it is the gRPC service only.

## Add a case

Cases are generated, not listed. In `corpus()` in `src/corpus.rs`, push a
`Query` in the family it belongs to, or add a family. Then refresh the
expected files and review the diff:

```sh
GRM_CONFORMANCE_UPDATE=1 cargo test -p grm-query-conformance
git diff --stat grm-query-conformance/expected
```

Select cases are added the same way, in `select_corpus()` in
`src/select/corpus.rs`, and aggregated ones in `aggregate_corpus()` in
`src/select/aggregate_corpus.rs`; the same command refreshes
`expected/select_answers.json` and `expected/select_aggregate_answers.json`.

A case id is a hash of the query, so adding cases does not rename the others.
Existing lines in `expected/answers.json` should change only when the graph or
a rule changed. A test fails when the file is stale.

To add a data shape, edit `src/graph.rs`. That changes many answers, so read
the diff with care.

## The other surfaces

Most query bugs have lived in the layers that turn a surface's input into the
typed request, not in the engine. So every corpus query also goes through
each surface, written the way a user of that surface writes it, and the answer
is judged against the evaluator exactly as the engine's is. Each surface has
one throwaway server or session for the whole corpus, on a port the operating
system picks on the loopback interface and a fresh temporary directory.

| Surface | Suites | Input | Where |
| --- | --- | --- | --- |
| gRPC workspace service | `grpc`, `grpc-explain`, `grpc-profile`, `grpc-select` for the select corpus and `grpc-select-aggregate` for the aggregate corpus | typed protobuf request | `tests/service_grpc.rs` |
| service-mode CLI | `cli-service`, `cli-service-explain`, `cli-service-profile` | command text | `grm-cli/tests/conformance_corpus.rs` |
| Flight Deck gateway | `gateway`, `gateway-explain`, `gateway-profile` | command text, posted to the query endpoint | `grm-flight-deck-gateway/tests/conformance_corpus.rs` |
| MCP, local mode | `mcp-local`, `mcp-local-explain`, `mcp-local-profile` | `grm_node_find` arguments; command text for explain and profile | `grm-mcp/tests/conformance_corpus.rs` |
| MCP, gRPC mode | `mcp-grpc`, `mcp-grpc-explain`, `mcp-grpc-profile` | the same | `grm-mcp/tests/conformance_corpus.rs` |
| Python `Session` | `python-embedded`, `python-embedded-explain`, `python-embedded-profile` | `node_find` keyword arguments | `tests/python_conformance_corpus.py` |
| Python `ServiceSession` | `python-service`, `python-service-explain`, `python-service-profile` | the same | `tests/python_conformance_corpus.py` |

An explain suite requires that explain does not fail for a query that has an
answer. A profile suite requires that profile reports as many rows as the
query has, and fails when the query is an error.

`src/surface.rs` writes a query as command text and as `grm_node_find`
arguments, and `src/service.rs` is the throwaway workspace service holding the
reference graph. The Python script needs the wheel, so it is not part of
`cargo test`; CI runs it next to the Python smoke tests:

```sh
maturin build --manifest-path grm-python/Cargo.toml --out dist
python -m pip install dist/*.whl
python tests/python_conformance_corpus.py
```

It reads `expected/graph.json`, `expected/answers.json` and the two lists
below, and holds them to account as the Rust suites do.

### Queries a surface cannot write

A query a surface has no way to write is neither a pass nor a failure there.
`not_expressible.json` lists those queries by reason, with the suites each
reason applies to. A renderer refuses to write such a query and gives the
reason; the list must name exactly the queries refused, so a query cannot
drop out of a suite unseen:

- `NOT LISTED`: a query was refused and is not listed for the suite;
- `LISTED BUT EXPRESSIBLE`: a listed query was written after all;
- `LISTED FOR ANOTHER REASON`: the reasons differ.

Command text can write every query of the corpus. An empty filter value, and
a value with an operator in it that would move the split of its term, are
written in quotes: a quoted character is never part of an operator, and a
quoted string may be empty. `command_lines_read_back_as_the_query` checks the
renderer's reading of that grammar against the command parser. The gateway
refuses `return=edge` on purpose.

## Known failures

`known_failures.json` lists the checks that fail today, grouped by apparent
cause. Each group says which surface it is seen on, what goes wrong there,
which rule decides it, how sure we are, and where the issue is (`UNFILED`
until one is filed). Each check has its id and reproduction, which is the
query as the surface took it. A group's `surface` is `engine` or one of the
surfaces above, and every check in it comes from a suite of that surface. Its
`status` is `engine-bug`, `surface-bug` when the engine is right and the
surface's translation is wrong, or `open-question` when no stated rule decides
the case.

The suite holds the list to account in both directions:

- a check that fails and is not listed fails the suite (`NEW FAILURE`);
- a check that is listed and passes fails the suite (`LISTED BUT PASSING`);
- a check that is listed and no longer exists fails the suite
  (`LISTED BUT GONE`).

To see what a suite found without reading a panic, set
`GRM_CONFORMANCE_DUMP` to a directory: each surface suite writes
`<suite>.json` there with its failures and the queries it could not write.

So when the engine, or a surface, and the evaluator disagree on a new case:

1. Work out which side is wrong. If the evaluator misreads a rule, fix the
   evaluator.
2. If the engine or the surface is wrong, do not bend the evaluator or the
   renderer and do not delete the case. Add the check to the group with the
   same cause, or start a group. The failure message gives the id and the
   reproduction.
3. If no rule decides it, list it with the status `open-question` and ask.

When an engine fix lands, the suite fails with `LISTED BUT PASSING` until the
fixed checks are taken off the list.

Check ids are `<suite>/<case id>`. The engine's suites are `conformance` and
the property suites `pages`, `limit-prefix`, `filter-narrows`, `root-of-edge`,
`mirror`, `partition` and `profile-rows`, and for select `select`,
`select-pages`, `select-find`, `select-aggregate` and
`select-aggregate-rows`; the surface suites are in the table
above. `SUITES` in `src/known.rs` is the whole list.
