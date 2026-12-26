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

## Add a case

Cases are generated, not listed. In `corpus()` in `src/corpus.rs`, push a
`Query` in the family it belongs to, or add a family. Then refresh the
expected files and review the diff:

```sh
GRM_CONFORMANCE_UPDATE=1 cargo test -p grm-query-conformance
git diff --stat grm-query-conformance/expected
```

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
| gRPC workspace service | `grpc`, `grpc-explain`, `grpc-profile` | typed protobuf request | `tests/service_grpc.rs` |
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

Command text cannot hold an empty filter value, or a value with an operator
in it that moves the split of its term. `command_lines_read_back_as_the_query`
checks the renderer's reading of that grammar against the command parser. The
gateway also refuses `return=edge` on purpose.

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
`mirror`, `partition` and `profile-rows`; the surface suites are in the table
above. `SUITES` in `src/known.rs` is the whole list.
