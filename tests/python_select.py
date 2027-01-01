"""``select`` through the Python bindings.

``select`` is the typed request that returns rows of several columns (ADR
0017 step 1). Every case runs through an embedded ``Session`` and through a
``ServiceSession`` on a throwaway local workspace server, and the two must
answer alike. The arguments are data: there is no query text, and the
service is sent the typed request.

A second throwaway server, which lets a select match one path, checks that
the service's bound on a select's work is reported and not worked around.

Run it as CI does, with the wheel installed::

    python tests/python_select.py
"""

import datetime as dt
import os
import socket
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any, Dict, Iterator, List, Optional, Tuple, cast
from contextlib import contextmanager

from grm_rs import GrmError, ServiceSession, Session


ROOT = Path(__file__).resolve().parents[1]
WORKSPACE = "python-select"

# One work session that worked on two projects:
#
# | project     | minutes | on         |
# |-------------|---------|------------|
# | grm-rs      | 90      | 2026-12-26 |
# | flight-deck | (none)  | 2026-12-27 |
STEP = {
    "dir": "out",
    "link": "WORKED_ON",
    "model": "Project",
    "edge_alias": "w",
    "end_alias": "p",
}


def field(name: str, kind: str) -> Dict[str, Any]:
    return {"name": name, "type": kind, "required": False}


def load(session: Any) -> Dict[str, int]:
    session.model_create(
        "WorkSession", "sessionId", [field("title", "string"), field("day", "date")]
    )
    session.model_create("Project", "projectId", [field("name", "string")])
    session.link_create(
        "WORKED_ON",
        "WorkSession",
        "Project",
        "workedOnId",
        [field("minutes", "int"), field("on", "date")],
    )
    morning = session.node_create(
        "WorkSession", {"title": "Morning", "day": dt.date(2026, 12, 26)}
    )
    grm = session.node_create("Project", {"name": "grm-rs"})
    deck = session.node_create("Project", {"name": "flight-deck"})
    session.edge_create(
        "WORKED_ON",
        morning["id"],
        grm["id"],
        {"minutes": 90, "on": dt.date(2026, 12, 26)},
    )
    session.edge_create(
        "WORKED_ON", morning["id"], deck["id"], {"on": dt.date(2026, 12, 27)}
    )
    return {"morning": morning["id"], "grm": grm["id"], "deck": deck["id"]}


def minutes_per_project(session: Any, **extra: Any) -> Any:
    """Project name and minutes on the link, most minutes first."""
    arguments: Dict[str, Any] = {
        "steps": [STEP],
        "columns": [
            {"var": "p", "field": "name"},
            {"var": "w", "field": "minutes", "name": "minutes"},
        ],
        "order": [{"column": "minutes", "direction": "desc"}],
    }
    arguments.update(extra)
    return session.select("WorkSession", **arguments)


def check_rows_and_columns(surface: str, session: Any) -> None:
    result = minutes_per_project(session)
    assert result == {
        "columns": [
            {"name": "p.name", "kind": "value", "type": "string"},
            {"name": "minutes", "kind": "value", "type": "int"},
        ],
        # Descending order puts the missing value first.
        "rows": [["flight-deck", None], ["grm-rs", 90]],
    }, f"{surface}: {result}"

    ascending = minutes_per_project(session, order=[{"column": "minutes"}])
    assert ascending["rows"] == [["grm-rs", 90], ["flight-deck", None]], (
        f"{surface}: {ascending}"
    )


def check_whole_records_and_ids(surface: str, session: Any, ids: Dict[str, int]) -> None:
    result = session.select(
        "WorkSession",
        alias="s",
        steps=[{"dir": "out", "model": "Project", "edge_filters": {"minutes": 90}}],
        columns=[
            {"var": "s"},
            {"var": "edge"},
            {"var": "end", "field": "id"},
            {"var": "edge", "field": "from", "name": "from"},
            {"var": "s", "field": "day"},
        ],
    )
    assert result["columns"] == [
        {"name": "s", "kind": "node", "model": "WorkSession"},
        {"name": "edge", "kind": "edge", "model": "WORKED_ON"},
        {"name": "end.id", "kind": "value", "type": "int"},
        {"name": "from", "kind": "value", "type": "int"},
        {"name": "s.day", "kind": "value", "type": "date"},
    ], f"{surface}: {result['columns']}"
    assert len(result["rows"]) == 1, f"{surface}: {result}"
    node, edge, end_id, from_id, day = result["rows"][0]
    # A whole record is the dict a find returns.
    assert node == session.node_find("WorkSession")[0], f"{surface}: {node}"
    assert edge == session.edge_find("WORKED_ON", {"minutes": 90})[0], f"{surface}: {edge}"
    assert end_id == ids["grm"], f"{surface}: {end_id}"
    assert from_id == ids["morning"], f"{surface}: {from_id}"
    assert day == {"$grm_type": "date", "value": "2026-12-26"}, f"{surface}: {day}"


def names(result: Any) -> List[str]:
    return [row[0] for row in result["rows"]]


def check_filters_at_every_position(surface: str, session: Any) -> None:
    def select(filters: Any = None, **step: Any) -> List[str]:
        return names(
            session.select(
                "WorkSession",
                filters,
                steps=[dict(STEP, **step)],
                columns=[{"var": "p", "field": "name"}],
                order=[{"var": "p", "field": "name"}],
            )
        )

    both = ["flight-deck", "grm-rs"]
    # Python's own typed values, tagged values and plain strings all reach
    # the engine as the typed value of the field.
    assert select({"day": dt.date(2026, 12, 26)}) == both, surface
    assert select({"day": {"$grm_type": "date", "value": "2026-12-26"}}) == both, surface
    assert select({"day": "2026-12-26"}) == both, surface
    assert select({"day>": "2026-12-26"}) == [], surface
    assert select({"title~": "Morn"}) == both, surface
    assert select(edge_filters={"on>=": "2026-12-27"}) == ["flight-deck"], surface
    assert select(edge_filters={"on": dt.date(2026, 12, 26)}) == ["grm-rs"], surface
    assert select(edge_filters={"minutes>=": 90}) == ["grm-rs"], surface
    assert select(edge_filters={"minutes": "90"}) == ["grm-rs"], surface
    assert select(end_filters={"name~": "deck"}) == ["flight-deck"], surface
    assert select({"day": "2026-12-26"}, end_filters={"name!": "grm-rs"}) == [
        "flight-deck"
    ], surface

    for arguments, expected in [
        (({"day": "tomorrow"},), "predicate field 'day' for model 'WorkSession' must be date"),
        (({"nope": 1},), "unknown field 'nope' for model 'WorkSession'"),
    ]:
        try:
            select(*arguments)
        except GrmError as exc:
            assert expected in str(exc), f"{surface}: {exc}"
        else:
            raise AssertionError(f"{surface}: {arguments} should be refused")
    try:
        select(edge_filters={"minutes": True})
    except GrmError as exc:
        assert "predicate field 'minutes' for link 'WORKED_ON'" in str(exc), (
            f"{surface}: {exc}"
        )
    else:
        raise AssertionError(f"{surface}: a bool is not an int")


def check_distinct_and_paging(surface: str, session: Any, ids: Dict[str, int]) -> None:
    def titles(**extra: Any) -> List[List[Any]]:
        return cast(
            List[List[Any]],
            session.select(
                "WorkSession",
                steps=[{"dir": "out", "link": "WORKED_ON", "model": "Project"}],
                columns=[{"var": "root", "field": "title"}],
                **extra,
            )["rows"],
        )

    # One row per matched path: the session reaches two projects.
    assert titles() == [["Morning"], ["Morning"]], surface
    assert titles(distinct=True) == [["Morning"]], surface
    assert titles(limit=1, offset=1) == [["Morning"]], surface
    assert titles(offset=2) == [], surface
    assert titles(limit=0) == [], surface
    assert titles(id=ids["morning"]) == [["Morning"], ["Morning"]], surface
    assert titles(id=ids["grm"]) == [], surface

    # With no steps the rows come from the root alone.
    flat = session.select(
        "Project", columns=[{"var": "root", "field": "name"}], order=[{"column": "root.name"}]
    )
    assert flat["rows"] == [["flight-deck"], ["grm-rs"]], f"{surface}: {flat}"


def check_mistakes(surface: str, session: Any) -> None:
    refused = [
        (GrmError, {"columns": [{"var": "nobody", "field": "name"}]}, "unknown name 'nobody'"),
        (GrmError, {"columns": [{"var": "p", "field": "nope"}]}, "unknown field 'nope'"),
        (GrmError, {"columns": []}, "a select needs at least one column"),
        (GrmError, {"order": [{"column": "nope"}]}, "unknown order column 'nope'"),
        (
            GrmError,
            {"steps": [dict(STEP, dir="in")]},
            "WORKED_ON",
        ),
        (
            GrmError,
            {"distinct": True, "order": [{"var": "root", "field": "title"}]},
            "a distinct select can only be ordered by",
        ),
        # The shape of the arguments is checked before anything runs.
        (TypeError, {"columns": "p.name"}, "columns must be a list of dicts"),
        (TypeError, {"columns": [{"var": "p", "sum": "minutes"}]}, "unknown field `sum`"),
        (TypeError, {"steps": [dict(STEP, dir="sideways")]}, "via direction must be one of"),
        (TypeError, {"steps": [{"dir": "out"}]}, "missing field `model`"),
        (TypeError, {"steps": ["out:WORKED_ON:Project"]}, "steps must be a list of dicts"),
        (
            TypeError,
            {"order": [{"column": "minutes", "var": "w", "field": "minutes"}]},
            "an order term is either a column",
        ),
        (TypeError, {"order": [{"column": "minutes", "direction": "down"}]}, "asc or desc"),
    ]
    for error, extra, expected in refused:
        try:
            minutes_per_project(session, **extra)
        except error as exc:
            assert expected in str(exc), f"{surface} {extra}: {exc}"
        else:
            raise AssertionError(f"{surface}: {extra} should be refused")

    # There is no way to hand select a query as text.
    for extra in ({"query": "MATCH (s) RETURN s"}, {"command": "select WorkSession"}):
        try:
            minutes_per_project(session, **extra)
        except TypeError:
            pass
        else:
            raise AssertionError(f"{surface}: {extra} should be refused")

    try:
        session.select("Nope", columns=[{"var": "root"}])
    except GrmError:
        pass
    else:
        raise AssertionError(f"{surface}: an unknown model should be refused")


def run(surface: str, session: Any) -> Any:
    assert "select" in session.capabilities(), surface
    ids = load(session)
    check_rows_and_columns(surface, session)
    check_whole_records_and_ids(surface, session, ids)
    check_filters_at_every_position(surface, session)
    check_distinct_and_paging(surface, session, ids)
    check_mistakes(surface, session)
    return minutes_per_project(session)


def check_the_service_bound(session: Any) -> None:
    """On a service that lets a select match one path."""
    load(session)
    try:
        minutes_per_project(session)
    except GrmError as exc:
        assert "this select matches too many paths" in str(exc), exc
        assert "max_select_paths is 1" in str(exc), exc
    else:
        raise AssertionError("a select over the service's bound must fail")

    # A filter that leaves one path is under the bound.
    narrowed = minutes_per_project(session, steps=[dict(STEP, edge_filters={"minutes": 90})])
    assert narrowed["rows"] == [["grm-rs", 90]], narrowed
    # With a limit and no order the match stops at the rows it returns.
    first = minutes_per_project(session, order=None, limit=1)
    assert len(first["rows"]) == 1, first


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


@contextmanager
def throwaway_service(
    server_binary: Path, environment: Dict[str, str]
) -> Iterator[ServiceSession]:
    """A session on a server whose port and workspaces belong to this run."""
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
            env=dict(os.environ, **environment),
        )
        try:
            yield service_session(f"http://127.0.0.1:{port}", server)
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)


def main() -> None:
    embedded = run("python-embedded", Session())

    subprocess.run(
        ["cargo", "build", "-p", "grm-service-api", "--bin", "grm-local-workspace-server"],
        cwd=ROOT,
        check=True,
    )
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    if not target_dir.is_absolute():
        target_dir = ROOT / target_dir
    server_binary = target_dir / "debug" / "grm-local-workspace-server"

    with throwaway_service(server_binary, {}) as session:
        service = run("python-service", session)
    assert service == embedded, f"{service} != {embedded}"

    with throwaway_service(
        server_binary, {"GRM_SERVICE_MAX_SELECT_PATHS": "1"}
    ) as session:
        check_the_service_bound(session)

    print("python select ok: two surfaces, and the service bound")


if __name__ == "__main__":
    main()
