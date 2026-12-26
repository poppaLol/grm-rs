"""Plain string filter values through the Python bindings.

A filter value given as a ``str`` is the text of the value: ``node_find``,
``edge_find``, ``explain_node_find`` and ``profile_node_find`` type it from
the field's declared type, by the rule command text follows, before the find
runs. A value given already typed (an ``int``, a ``float``, a ``bool``, a
tagged dict) is not converted and is checked strictly, as before.

Every case runs through an embedded ``Session`` and through a
``ServiceSession`` on a throwaway local workspace server.

Run it as CI does, with the wheel installed::

    python tests/python_filter_typing.py
"""

import os
import socket
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any, Dict, List, Optional, Tuple, cast

from grm_rs import GrmError, ServiceSession, Session


ROOT = Path(__file__).resolve().parents[1]
WORKSPACE = "python-filter-typing"

# The rows of the graph, by label:
#
# | label | code | n | score | ok    | on         | at                   |
# |-------|------|---|-------|-------|------------|----------------------|
# | a     | 42   | 1 | 0.5   | true  | 2026-01-01 | 2026-01-01T00:00:00Z |
# | b     | 7    | 5 | 1.5   | false | 2026-06-15 | 2026-06-15T12:00:00Z |
# | c     | x42  | 9 | 2.5   | true  | 2026-12-20 | 2026-12-20T09:00:00Z |
#
# HAS joins a to b (w 1, on 2026-01-01), b to c (w 5, on 2026-06-15) and
# c to a (w 9, on 2026-12-31).
EVENTS = [
    ("a", "42", 1, 0.5, True, "2026-01-01", "2026-01-01T00:00:00Z"),
    ("b", "7", 5, 1.5, False, "2026-06-15", "2026-06-15T12:00:00Z"),
    ("c", "x42", 9, 2.5, True, "2026-12-20", "2026-12-20T09:00:00Z"),
]
LINKS = [(1, "2026-01-01"), (5, "2026-06-15"), (9, "2026-12-31")]

# The labels each operator selects when the middle row's value is the one
# compared with.
BY_OPERATOR = [
    ("", ["b"]),
    ("!", ["a", "c"]),
    ("<", ["a"]),
    ("<=", ["a", "b"]),
    (">", ["c"]),
    (">=", ["b", "c"]),
]

VIA = [{"dir": "out", "link": "HAS", "model": "Event"}]


def tagged(kind: str, value: str) -> Dict[str, str]:
    return {"$grm_type": kind, "value": value}


def field(name: str, kind: str) -> Dict[str, Any]:
    return {"name": name, "type": kind, "required": False}


def load(session: Any) -> None:
    session.model_create(
        "Event",
        "eventId",
        [
            field("label", "string"),
            field("code", "string"),
            field("n", "int"),
            field("score", "float"),
            field("ok", "bool"),
            field("on", "date"),
            field("at", "datetime"),
        ],
    )
    session.link_create(
        "HAS", "Event", "Event", "hasId", [field("w", "int"), field("on", "date")]
    )
    ids = []
    for label, code, n, score, ok, on, at in EVENTS:
        node = session.node_create(
            "Event",
            {
                "label": label,
                "code": code,
                "n": n,
                "score": score,
                "ok": ok,
                "on": tagged("date", on),
                "at": tagged("datetime", at),
            },
        )
        ids.append(node["id"])
    for index, (w, on) in enumerate(LINKS):
        session.edge_create(
            "HAS",
            ids[index],
            ids[(index + 1) % len(ids)],
            {"w": w, "on": tagged("date", on)},
        )


def labels(session: Any, filters: Optional[Dict[str, Any]], **options: Any) -> List[str]:
    rows = session.node_find("Event", filters, order="n:asc", **options)
    return [row["props"]["label"] for row in rows]


def weights(session: Any, filters: Dict[str, Any]) -> List[int]:
    rows = session.edge_find("HAS", {**filters, "order": "w:asc"})
    return [row["props"]["w"] for row in rows]


def refused(surface: str, what: str, call: Any, message: str) -> None:
    try:
        call()
    except GrmError as error:
        assert message in str(error), f"{surface} {what}: {error}"
        return
    raise AssertionError(f"{surface} {what}: accepted, expected '{message}'")


def check_every_operator(surface: str, session: Any) -> None:
    # (field, the middle row's value as text, the same value typed)
    cases: List[Tuple[str, str, Any]] = [
        ("n", "5", 5),
        ("score", "1.5", 1.5),
        ("on", "2026-06-15", tagged("date", "2026-06-15")),
        ("at", "2026-06-15T12:00:00Z", tagged("datetime", "2026-06-15T12:00:00Z")),
    ]
    for name, text, typed in cases:
        for suffix, expected in BY_OPERATOR:
            key = f"{name}{suffix}"
            for value in (text, typed):
                found = labels(session, {key: value})
                assert found == expected, f"{surface} {key}={value!r}: {found}"
                # The one-argument form takes the simple find path.
                simple = sorted(
                    row["props"]["label"]
                    for row in session.node_find("Event", {key: value})
                )
                assert simple == expected, f"{surface} simple {key}={value!r}: {simple}"

    # bool: false sorts before true, and only row b is false.
    for suffix, expected in [
        ("", ["b"]),
        ("!", ["a", "c"]),
        ("<", []),
        ("<=", ["b"]),
        (">", ["a", "c"]),
        (">=", ["a", "b", "c"]),
    ]:
        key = f"ok{suffix}"
        for value in ("false", False):
            found = labels(session, {key: value})
            assert found == expected, f"{surface} {key}={value!r}: {found}"


def check_string_fields_keep_their_text(surface: str, session: Any) -> None:
    assert labels(session, {"code": "42"}) == ["a"], surface
    assert labels(session, {"code": "7"}) == ["b"], surface
    assert labels(session, {"code~": "42"}) == ["a", "c"], surface
    # A number is not text: a string field still refuses it.
    refused(
        surface,
        "code=42",
        lambda: labels(session, {"code": 42}),
        "predicate field 'code' for model 'Event' must be string",
    )


def check_datetime_with_an_offset(surface: str, session: Any) -> None:
    # 10:00 at +01:00 is 09:00 UTC, the instant row c holds.
    at = "2026-12-20T10:00:00+01:00"
    for key, expected in [
        ("at", ["c"]),
        ("at<", ["a", "b"]),
        ("at>=", ["c"]),
        ("at!", ["a", "b"]),
    ]:
        found = labels(session, {key: at})
        assert found == expected, f"{surface} {key}: {found}"
    # Text without an offset names no instant.
    refused(
        surface,
        "at without an offset",
        lambda: labels(session, {"at": "2026-12-20T10:00:00"}),
        "predicate field 'at' for model 'Event' must be datetime: "
        "expected RFC3339 datetime with explicit offset, got '2026-12-20T10:00:00'",
    )


def check_text_that_does_not_fit(surface: str, session: Any) -> None:
    for filters, message in [
        (
            {"n": "abc"},
            "predicate field 'n' for model 'Event' must be int: "
            "expected int value, got 'abc'",
        ),
        (
            {"score>": "fast"},
            "predicate field 'score' for model 'Event' must be float: "
            "expected finite float value, got 'fast'",
        ),
        (
            {"ok": "yes"},
            "predicate field 'ok' for model 'Event' must be bool: "
            "expected bool value (true/false), got 'yes'",
        ),
        (
            {"on<=": "June"},
            "predicate field 'on' for model 'Event' must be date: "
            "expected canonical date value YYYY-MM-DD, got 'June'",
        ),
        (
            {"at": "2026-06-15"},
            "predicate field 'at' for model 'Event' must be datetime: "
            "expected RFC3339 datetime with explicit offset, got '2026-06-15'",
        ),
    ]:
        refused(surface, f"node_find {filters}", lambda: labels(session, filters), message)
        refused(
            surface,
            f"simple node_find {filters}",
            lambda: session.node_find("Event", filters),
            message,
        )
        refused(
            surface,
            f"explain_node_find {filters}",
            lambda: session.explain_node_find("Event", filters),
            message,
        )
        refused(
            surface,
            f"profile_node_find {filters}",
            lambda: session.profile_node_find("Event", filters),
            message,
        )
    for filters, message in [
        (
            {"w": "abc"},
            "predicate field 'w' for link 'HAS' must be int: "
            "expected int value, got 'abc'",
        ),
        (
            {"on>": "June"},
            "predicate field 'on' for link 'HAS' must be date: "
            "expected canonical date value YYYY-MM-DD, got 'June'",
        ),
    ]:
        refused(surface, f"edge_find {filters}", lambda: weights(session, filters), message)
    # A typed value of the wrong kind is still refused, unconverted.
    refused(
        surface,
        "n=1.5",
        lambda: labels(session, {"n": 1.5}),
        "predicate field 'n' for model 'Event' must be int",
    )


def check_traversal_filters(surface: str, session: Any) -> None:
    # Each row's one outgoing edge leads to the next row round the ring.
    cases: List[Tuple[Dict[str, Any], Dict[str, Any], List[str]]] = [
        ({"on>=": "2026-06-15"}, {}, ["b", "c"]),
        ({"n!": "5"}, {}, ["a", "c"]),
        ({"ok": "true"}, {"w>": "1"}, ["a", "c"]),
        ({}, {"on<": "2026-06-15"}, ["b"]),
        (
            {"at": "2026-12-20T10:00:00+01:00"},
            {"w<=": "5", "on": "2026-06-15"},
            ["c"],
        ),
    ]
    for end_filters, edge_filters, expected in cases:
        found = labels(
            session,
            None,
            via=VIA,
            end_filters=end_filters,
            edge_filters=edge_filters,
            return_="end",
        )
        assert found == expected, f"{surface} end {end_filters} edge {edge_filters}: {found}"

    # A root filter given as text alongside the traversal.
    found = labels(
        session,
        {"on": "2026-01-01"},
        via=VIA,
        end_filters={"score<": "2"},
        edge_filters={"w": "1"},
        return_="end",
    )
    assert found == ["b"], f"{surface}: {found}"

    for end_filters, edge_filters, message in [
        (
            {"on": "June"},
            {},
            "predicate field 'on' for model 'Event' must be date: "
            "expected canonical date value YYYY-MM-DD, got 'June'",
        ),
        (
            {},
            {"w>=": "heavy"},
            "predicate field 'w' for link 'HAS' must be int: "
            "expected int value, got 'heavy'",
        ),
    ]:
        refused(
            surface,
            f"end {end_filters} edge {edge_filters}",
            lambda: labels(
                session,
                None,
                via=VIA,
                end_filters=end_filters,
                edge_filters=edge_filters,
                return_="end",
            ),
            message,
        )


def check_edge_find(surface: str, session: Any) -> None:
    for filters, expected in [
        ({"w": "5"}, [5]),
        ({"w!": "5"}, [1, 9]),
        ({"w<": "5"}, [1]),
        ({"w<=": "5"}, [1, 5]),
        ({"w>": "5"}, [9]),
        ({"w>=": "5"}, [5, 9]),
        ({"on": "2026-06-15"}, [5]),
        ({"on!": "2026-06-15"}, [1, 9]),
        ({"on<": "2026-06-15"}, [1]),
        ({"on<=": "2026-06-15"}, [1, 5]),
        ({"on>": "2026-06-15"}, [9]),
        ({"on>=": "2026-06-15"}, [5, 9]),
        # Typed values, as before.
        ({"w>=": 5}, [5, 9]),
        ({"on>=": tagged("date", "2026-06-15")}, [5, 9]),
    ]:
        found = weights(session, filters)
        assert found == expected, f"{surface} {filters}: {found}"


def check_explain_and_profile(surface: str, session: Any) -> None:
    """Explain and profile take the same filters as the find they describe."""
    filters = {"on>=": "2026-06-15", "n<": "9"}
    assert labels(session, filters) == ["b"], surface
    plan = session.explain_node_find("Event", filters)
    assert plan["command"] == "node.find", f"{surface}: {plan}"
    profile = session.profile_node_find("Event", filters)
    assert profile["result_rows"] == 1, f"{surface}: {profile}"
    traversed = session.profile_node_find(
        "Event",
        {"n": "1"},
        via=VIA,
        end_filters={"on": "2026-06-15"},
        edge_filters={"w": "1"},
        return_="end",
    )
    assert traversed["result_rows"] == 1, f"{surface}: {traversed}"


def run(surface: str, session: Any) -> None:
    load(session)
    check_every_operator(surface, session)
    check_string_fields_keep_their_text(surface, session)
    check_datetime_with_an_offset(surface, session)
    check_text_that_does_not_fit(surface, session)
    check_traversal_filters(surface, session)
    check_edge_find(surface, session)
    check_explain_and_profile(surface, session)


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
    run("python-embedded", Session())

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
            run("python-service", service_session(f"http://127.0.0.1:{port}", server))
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)

    print("python filter typing ok: two surfaces")


if __name__ == "__main__":
    main()
