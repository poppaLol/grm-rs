# grm-query-conformance

A dev-only kit for finding `node.find` query bugs systematically. It is not
published and no published crate depends on it.

It holds four things:

- **A fixed reference graph** (`src/graph.rs`): 25 nodes and 42 edges with
  awkward shapes. Every node and edge has a unique `key`, so answers can be
  compared across backends whose internal ids differ.
- **A reference evaluator** (`src/evaluator.rs`): a naive `node.find` that
  shares no code with the engine. It is the statement of the right answer.
- **A generated corpus** (`src/corpus.rs`): about a thousand queries, each
  with a stable id and a CLI-style description that is also its reproduction.
- **Checks**: the engine against the evaluator (`tests/conformance.rs`), and
  properties that need no reference (`tests/properties.rs`).

`tests/evaluator_rules.rs` checks the evaluator itself against answers worked
out by hand.

Today the engine under test is the in-memory engine through the structured
`node.find` path (`src/engine.rs`). Other surfaces can reuse the graph, the
corpus and the judge, or read `expected/answers.json`.

## Run it

```sh
cargo test -p grm-query-conformance
```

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

## Known failures

`known_failures.json` lists the checks that fail today, grouped by apparent
cause. Each group says what the engine does wrong, which rule decides it, how
sure we are, and where the issue is. Each check has its id and reproduction.
A group's `status` is `engine-bug`, or `open-question` when no stated rule
decides the case.

The suite holds the list to account in both directions:

- a check that fails and is not listed fails the suite (`NEW FAILURE`);
- a check that is listed and passes fails the suite (`LISTED BUT PASSING`);
- a check that is listed and no longer exists fails the suite
  (`LISTED BUT GONE`).

So when the engine and the evaluator disagree on a new case:

1. Work out which side is wrong. If the evaluator misreads a rule, fix the
   evaluator.
2. If the engine is wrong, do not bend the evaluator and do not delete the
   case. Add the check to the group with the same cause, or start a group.
   The failure message gives the id and the reproduction.
3. If no rule decides it, list it with the status `open-question` and ask.

When an engine fix lands, the suite fails with `LISTED BUT PASSING` until the
fixed checks are taken off the list.

Check ids are `<suite>/<case id>`. The suites are `conformance` and the
property suites `pages`, `limit-prefix`, `filter-narrows`, `root-of-edge`,
`mirror`, `partition` and `profile-rows`.
