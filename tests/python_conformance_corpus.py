"""The query conformance corpus through the Python bindings.

Every query of ``grm-query-conformance/expected/answers.json`` is run through
an embedded ``Session`` and through a ``ServiceSession`` on a throwaway local
workspace server, and the rows are compared with the reference evaluator's
expected answer. ``explain_node_find`` and ``profile_node_find`` are checked
for the same queries.

Nothing here decides an answer, and nothing is skipped: a disagreement must be
listed in ``grm-query-conformance/known_failures.json`` for its suite, and a
listed disagreement must still happen. See the README of that crate.

Run it as CI does, with the wheel installed::

    python tests/python_conformance_corpus.py
"""

import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any, Callable, Dict, List, Optional, Tuple, cast

from grm_rs import ServiceSession, Session


ROOT = Path(__file__).resolve().parents[1]
KIT = ROOT / "grm-query-conformance"
WORKSPACE = "python-conformance"

# A filter map key is the field and this suffix.
SUFFIX = {"eq": "", "ne": "!", "gt": ">", "ge": ">=", "lt": "<", "le": "<=", "contains": "~"}
PLAIN_KINDS = {"string", "int", "float", "bool"}

Query = Dict[str, Any]
Verdict = Optional[str]


def read(relative: str) -> Any:
    return json.loads((KIT / relative).read_text(encoding="utf-8"))


def python_value(value: Dict[str, Any]) -> Any:
    """A neutral typed value as the bindings take it: a plain Python value, or
    the tagged dict of ``grm_rs.typing.TypedPrimitiveValue``."""
    if value["kind"] in PLAIN_KINDS:
        return value["value"]
    return {"$grm_type": value["kind"], "value": value["value"]}


def python_props(props: Dict[str, Any]) -> Dict[str, Any]:
    return {name: python_value(value) for name, value in props.items()}


def python_fields(fields: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
    return [
        {"name": field["name"], "type": field["kind"], "required": field["required"]}
        for field in fields
    ]


def load_graph(session: Any, graph: Dict[str, Any]) -> None:
    for model in graph["node_models"]:
        session.model_create(
            model["name"], model["id_field"], python_fields(model["fields"])
        )
    for link in graph["edge_models"]:
        session.link_create(
            link["name"],
            link["from"],
            link["to"],
            link["id_field"],
            python_fields(link["fields"]),
        )
    node_ids = {}
    for node in graph["nodes"]:
        created = session.node_create(node["model"], python_props(node["props"]))
        node_ids[node["key"]] = created["id"]
    for edge in graph["edges"]:
        session.edge_create(
            edge["model"],
            node_ids[edge["from"]],
            node_ids[edge["to"]],
            python_props(edge["props"]),
        )


class NotExpressible(Exception):
    """The bindings cannot write the query. The text is the reason used in
    ``not_expressible.json``."""


def filter_map(filters: List[Dict[str, Any]]) -> Optional[Dict[str, Any]]:
    if not filters:
        return None
    result: Dict[str, Any] = {}
    for item in filters:
        key = item["field"] + SUFFIX[item["op"]]
        if key in result:
            raise NotExpressible("duplicate-filter-key")
        result[key] = python_value(item["value"])
    return result


def find_arguments(query: Query) -> Tuple[str, Optional[Dict[str, Any]], Dict[str, Any]]:
    """The query as ``node_find(model, filters, **options)`` takes it. Only
    what the query has is passed, as a caller would write it."""
    options: Dict[str, Any] = {}
    if query["via"]:
        options["via"] = [
            {
                "dir": step["dir"],
                "link": step["link"] if step["link"] is not None else "*",
                "model": step["end"],
            }
            for step in query["via"]
        ]
        options["return_"] = query["return"]
    end_filters = filter_map(query["end_filters"])
    if end_filters is not None:
        options["end_filters"] = end_filters
    edge_filters = filter_map(query["edge_filters"])
    if edge_filters is not None:
        options["edge_filters"] = edge_filters
    if query["order"]:
        options["order"] = ",".join(
            f"{term['field']}:{'desc' if term['desc'] else 'asc'}"
            for term in query["order"]
        )
    if query["limit"] is not None:
        options["limit"] = query["limit"]
    if query["offset"] is not None:
        options["offset"] = query["offset"]
    return query["root"], filter_map(query["root_filters"]), options


def judge(query: Query, expected: Dict[str, Any], run: Callable[[], List[str]]) -> Verdict:
    """What ``compare::judge`` does. ``None`` is agreement."""
    try:
        rows = run()
    except Exception as exc:  # noqa: BLE001 - any failure is the surface's answer.
        if expected["outcome"] == "error":
            return None
        return f"expected {expected['keys']}, the bindings failed: {exc}"
    if expected["outcome"] == "error":
        return f"expected an error ({expected['why']}), the bindings returned {rows}"

    keys = expected["keys"]
    runs = [group for group in expected["groups"] for _ in group]
    start = min(query["offset"] or 0, len(runs))

    def disagreement(what: str) -> str:
        return f"{what}: expected {keys}, the bindings returned {rows}"

    if len(set(rows)) != len(rows):
        return disagreement("duplicate rows")
    everything = {key for group in expected["groups"] for key in group}
    if any(row not in everything for row in rows):
        return disagreement("rows that match nothing")
    if len(rows) < len(keys):
        return disagreement("missing rows")
    if len(rows) > len(keys):
        return disagreement("extra rows")
    for position, row in enumerate(rows):
        if row not in runs[start + position]:
            return disagreement("wrong order")
    return None


def judge_explain(expected: Dict[str, Any], run: Callable[[], Any]) -> Verdict:
    """Explain must not fail for a query that has an answer. A query whose
    answer is an error is not judged: explain does not run the query."""
    try:
        run()
    except Exception as exc:  # noqa: BLE001
        if expected["outcome"] == "rows":
            return f"explain failed: {exc}"
    return None


def judge_profile(expected: Dict[str, Any], run: Callable[[], Any]) -> Verdict:
    """Profile runs the query: it reports as many rows as the query has, and
    fails when the query is an error."""
    try:
        rows = run()["result_rows"]
    except Exception as exc:  # noqa: BLE001
        if expected["outcome"] == "error":
            return None
        return f"the query has {len(expected['keys'])} rows, profile failed: {exc}"
    if expected["outcome"] == "error":
        return f"expected an error ({expected['why']}), profile reports {rows} rows"
    if rows != len(expected["keys"]):
        return f"the query has {len(expected['keys'])} rows, profile reports {rows}"
    return None


class Suite:
    """One suite's results, reconciled with the two checked-in lists."""

    def __init__(self, name: str) -> None:
        self.name = name
        self.ran: Dict[str, str] = {}
        self.failed: Dict[str, str] = {}
        self.skipped: Dict[str, Tuple[str, str]] = {}

    def record(self, case_id: str, repro: str, verdict: Verdict) -> None:
        check = f"{self.name}/{case_id}"
        self.ran[check] = repro
        if verdict is not None:
            self.failed[check] = verdict

    def not_expressible(self, case_id: str, repro: str, reason: str) -> None:
        self.skipped[f"{self.name}/{case_id}"] = (repro, reason)

    def problems(self) -> List[str]:
        prefix = f"{self.name}/"
        listed = {
            check["id"]
            for group in read("known_failures.json")["groups"]
            for check in group["checks"]
            if check["id"].startswith(prefix)
        }
        problems = []
        for check, what in self.failed.items():
            if check not in listed:
                problems.append(f"NEW FAILURE {check}\n  {self.ran[check]}\n  {what}")
        for check in sorted(listed):
            if check not in self.ran:
                problems.append(
                    f"LISTED BUT GONE {check}: a known failure must stay in the corpus"
                )
            elif check not in self.failed:
                problems.append(
                    f"LISTED BUT PASSING {check}: remove it from known_failures.json\n"
                    f"  {self.ran[check]}"
                )

        unwritable = {
            f"{self.name}/{case['id']}": group["reason"]
            for group in read("not_expressible.json")["groups"]
            if self.name in group["suites"]
            for case in group["cases"]
        }
        for check, (repro, reason) in self.skipped.items():
            if check not in unwritable:
                problems.append(f"NOT LISTED {check} ({reason})\n  {repro}")
            elif unwritable[check] != reason:
                problems.append(
                    f"LISTED FOR ANOTHER REASON {check}: listed as "
                    f"{unwritable[check]}, found {reason}\n  {repro}"
                )
        for check in sorted(unwritable):
            if check not in self.skipped:
                problems.append(
                    f"LISTED BUT EXPRESSIBLE {check}: remove it from not_expressible.json"
                )

        print(
            f"suite '{self.name}': {len(self.ran) - len(self.failed)} agree, "
            f"{len(self.failed)} disagree, {len(self.skipped)} not expressible"
        )
        self.dump()
        if not self.ran and not self.skipped:
            problems.append(f"suite '{self.name}' ran nothing")
        return problems

    def dump(self) -> None:
        """With GRM_CONFORMANCE_DUMP set to a directory, write what the suite
        found there, as the Rust suites do."""
        directory = os.environ.get("GRM_CONFORMANCE_DUMP")
        if not directory:
            return
        found = {
            "suite": self.name,
            "ran": len(self.ran),
            "failed": [
                {"id": check, "repro": self.ran[check], "what": what}
                for check, what in sorted(self.failed.items())
            ],
            "not_expressible": [
                {"id": check, "repro": repro, "reason": reason}
                for check, (repro, reason) in sorted(self.skipped.items())
            ],
        }
        path = Path(directory) / f"{self.name}.json"
        path.write_text(json.dumps(found, indent=2), encoding="utf-8")


def row_keys(rows: List[Dict[str, Any]]) -> List[str]:
    return [row["props"]["key"] for row in rows]


def run_corpus(session: Any, surface: str, answers: List[Dict[str, Any]]) -> List[str]:
    find = Suite(surface)
    explain = Suite(f"{surface}-explain")
    profile = Suite(f"{surface}-profile")
    for record in answers:
        case_id, query, expected = record["id"], record["query"], record["expected"]
        try:
            model, filters, options = find_arguments(query)
        except NotExpressible as why:
            for suite in (find, explain, profile):
                suite.not_expressible(case_id, record["description"], str(why))
            continue
        call = ", ".join(
            [repr(model), repr(filters)]
            + [f"{name}={value!r}" for name, value in options.items()]
        )
        find.record(
            case_id,
            f"session.node_find({call})",
            judge(
                query,
                expected,
                lambda: row_keys(session.node_find(model, filters, **options)),
            ),
        )
        explain.record(
            case_id,
            f"session.explain_node_find({call})",
            judge_explain(
                expected, lambda: session.explain_node_find(model, filters, **options)
            ),
        )
        profile.record(
            case_id,
            f"session.profile_node_find({call})",
            judge_profile(
                expected, lambda: session.profile_node_find(model, filters, **options)
            ),
        )
    return find.problems() + explain.problems() + profile.problems()


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        address = cast(Tuple[str, int], sock.getsockname())
        return address[1]


def service_session(endpoint: str, server: "subprocess.Popen[str]") -> ServiceSession:
    """Create the workspace as soon as the server answers."""
    deadline = time.monotonic() + 15
    last_error: Optional[Exception] = None
    while time.monotonic() < deadline:
        if server.poll() is not None:
            raise RuntimeError(f"service exited with {server.returncode}")
        try:
            return ServiceSession(
                endpoint=endpoint, workspace_ref=WORKSPACE, mode="create"
            )
        except Exception as exc:  # noqa: BLE001 - reports the last startup failure.
            last_error = exc
            time.sleep(0.25)
    raise RuntimeError(f"service did not become ready: {last_error}")


def main() -> None:
    graph = read("expected/graph.json")
    answers = read("expected/answers.json")
    problems: List[str] = []

    embedded = Session()
    load_graph(embedded, graph)
    problems += run_corpus(embedded, "python-embedded", answers)

    subprocess.run(
        ["cargo", "build", "-p", "grm-service-api", "--bin", "grm-local-workspace-server"],
        cwd=ROOT,
        check=True,
    )
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    if not target_dir.is_absolute():
        target_dir = ROOT / target_dir
    server_binary = target_dir / "debug" / "grm-local-workspace-server"

    # The server, its port and its workspaces belong to this run alone.
    with TemporaryDirectory() as tmpdir:
        port = free_port()
        root = Path(tmpdir) / "workspaces"
        root.mkdir()
        root.chmod(0o700)
        server = subprocess.Popen(
            [str(server_binary), f"127.0.0.1:{port}", str(root)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            service = service_session(f"http://127.0.0.1:{port}", server)
            load_graph(service, graph)
            problems += run_corpus(service, "python-service", answers)
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)

    if problems:
        print(f"{len(problems)} problem(s):")
        print("\n".join(problems))
        sys.exit(1)
    print(f"python conformance corpus ok: {len(answers)} queries on two surfaces")


if __name__ == "__main__":
    main()
