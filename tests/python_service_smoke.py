import json
import os
import socket
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import cast

from grm_rs import Edge, GrmError, ServiceSession, WorkspaceGraphSession


ROOT = Path(__file__).resolve().parents[1]


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        address = cast(tuple[str, int], sock.getsockname())
        return address[1]


def wait_for_service(
    endpoint: str, workspace_ref: str, server: subprocess.Popen[str]
) -> None:
    deadline = time.monotonic() + 15
    last_error = None
    while time.monotonic() < deadline:
        if server.poll() is not None:
            stdout, stderr = server.communicate()
            raise RuntimeError(
                f"service exited with {server.returncode}:\n{stdout}{stderr}"
            )
        try:
            ServiceSession(
                endpoint=endpoint,
                workspace_ref=workspace_ref,
                mode="create",
            )
            return
        except Exception as exc:  # noqa: BLE001 - smoke test reports last startup failure.
            last_error = exc
            time.sleep(0.25)
    raise RuntimeError(f"service did not become ready: {last_error}")


def check_create_or_open_and_missing_workspace(endpoint: str, root: Path) -> None:
    # Opening a workspace that was never created says so, and writes nothing.
    before = sorted(path.name for path in root.iterdir())
    try:
        ServiceSession(endpoint=endpoint, workspace_ref="python-never-created")
    except GrmError as exc:
        message = str(exc)
        assert "NotFound" in message, message
        assert (
            "workspace 'python-never-created' does not exist; use create mode"
            in message
        ), message
        assert str(root) not in message, message
    else:
        raise AssertionError("opening a missing workspace must fail")
    assert sorted(path.name for path in root.iterdir()) == before

    # create-or-open creates the workspace the first time and opens it after.
    first = ServiceSession(
        endpoint=endpoint,
        workspace_ref="python-create-or-open",
        mode="create-or-open",
    )
    first.model_create(
        "Note", "noteId", [{"name": "text", "type": "string", "required": True}]
    )
    first.node_create("Note", {"text": "kept"})
    second = ServiceSession(
        endpoint=endpoint,
        workspace_ref="python-create-or-open",
        mode="create-or-open",
    )
    assert [note["props"]["text"] for note in second.node_find("Note")] == ["kept"]
    assert (root / "python-create-or-open.bin").exists()

    # Python's own typed values go to the service as the typed values it
    # stores, exactly as they do in an embedded session.
    import datetime as dt
    from decimal import Decimal

    second.model_create(
        "Reading",
        "readingId",
        [
            {"name": "at", "type": "datetime", "required": True},
            {"name": "amount", "type": "decimal", "required": True},
        ],
    )
    plus_one = dt.timezone(dt.timedelta(hours=1))
    reading = second.node_create(
        "Reading",
        {
            "at": dt.datetime(2026, 10, 8, 7, 58, tzinfo=plus_one),
            "amount": Decimal("7.50"),
        },
    )
    assert reading["props"] == {
        "at": {"$grm_type": "datetime", "value": "2026-10-08T06:58:00Z"},
        "amount": {"$grm_type": "decimal", "value": "7.5"},
    }, reading["props"]
    found = second.node_find(
        "Reading",
        {
            "at": dt.datetime(2026, 10, 8, 6, 58, tzinfo=dt.timezone.utc),
            "amount<=": Decimal("7.5"),
        },
    )
    assert [node["id"] for node in found] == [reading["id"]]
    try:
        second.node_find("Reading", {"at": dt.datetime(2026, 10, 8, 6, 58)})
    except TypeError as exc:
        assert "naive datetime" in str(exc)
    else:
        raise AssertionError("a naive datetime must be refused")

    # It never chooses a storage format version: only create does.
    try:
        ServiceSession(
            endpoint=endpoint,
            workspace_ref="python-create-or-open-versioned",
            mode="create-or-open",
            format_version=1,
        )
    except TypeError as exc:
        assert "format_version can only be set with mode='create'" in str(exc)
    else:
        raise AssertionError("create-or-open must refuse a format version")
    assert not (root / "python-create-or-open-versioned.bin").exists()

    try:
        ServiceSession(
            endpoint=endpoint,
            workspace_ref="python-bad-mode",
            mode="maybe",  # type: ignore[arg-type]
        )
    except TypeError as exc:
        assert "expected 'create', 'create-or-open', or 'open'" in str(exc)
    else:
        raise AssertionError("an unknown mode must be refused")


def main() -> None:
    subprocess.run(
        [
            "cargo",
            "build",
            "-p",
            "grm-service-api",
            "--bin",
            "grm-local-workspace-server",
        ],
        cwd=ROOT,
        check=True,
    )
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    if not target_dir.is_absolute():
        target_dir = ROOT / target_dir
    server_binary = target_dir / "debug" / "grm-local-workspace-server"

    with TemporaryDirectory() as tmpdir:
        port = free_port()
        endpoint = f"http://127.0.0.1:{port}"
        root = Path(tmpdir) / "workspaces"
        root.mkdir()
        root.chmod(0o700)
        server = subprocess.Popen(
            [
                str(server_binary),
                f"127.0.0.1:{port}",
                str(root),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            wait_for_service(endpoint, "python-service-ready", server)
            session = ServiceSession(
                endpoint=endpoint,
                workspace_ref="python-service-smoke",
                mode="create",
            )
            assert isinstance(session, WorkspaceGraphSession)
            session.model_create(
                "User",
                "userId",
                [{"name": "name", "type": "string", "required": True}],
            )
            session.model_create(
                "Post",
                "postId",
                [{"name": "title", "type": "string", "required": True}],
            )
            session.link_create(
                "Authored",
                "User",
                "Post",
                "authoredId",
                [{"name": "year", "type": "int", "required": True}],
            )
            ada = session.node_create("User", {"name": "Ada"})
            post = session.node_create("Post", {"title": "Traversal"})
            session.edge_create("Authored", ada["id"], post["id"], {"year": 2026})
            assert session.node_find("User", {"id": ada["id"]})[0]["props"]["name"] == "Ada"
            traversed = session.node_find(
                "User",
                {"name": "Ada"},
                via=[{"dir": "out", "link": "Authored", "model": "Post"}],
                end_filters={"title": "Traversal"},
                edge_filters={"year": 2026},
                return_="end",
                order="title:asc",
                limit=1,
                offset=0,
            )
            assert len(traversed) == 1
            assert traversed[0]["id"] == post["id"]
            authored_edges = session.node_find(
                "User",
                {"name": "Ada"},
                via=[{"dir": "out", "link": "Authored", "model": "Post"}],
                return_="edge",
            )
            assert len(authored_edges) == 1
            authored_entity = authored_edges[0]
            assert "type" in authored_entity
            authored_edge = cast(Edge, authored_entity)
            assert authored_edge["type"] == "Authored"
            assert authored_edge["from"] == ada["id"]
            assert authored_edge["to"] == post["id"]
            assert authored_edge["props"]["year"] == 2026
            explain = session.explain_node_find(
                "User",
                {"name": "Ada"},
                via=[{"dir": "out", "link": "Authored", "model": "Post"}],
                end_filters={"title": "Traversal"},
                return_="end",
            )
            assert explain["command"] == "node.find"
            assert any("ExpandOut" in step for step in explain["plan"]["steps"])
            profile = session.profile_node_find(
                "User",
                {"name": "Ada"},
                via=[{"dir": "out", "link": "Authored", "model": "Post"}],
                end_filters={"title": "Traversal"},
                return_="end",
            )
            assert profile["command"] == "node.find"
            assert profile["result_rows"] == 1
            assert isinstance(profile["elapsed"]["micros"], int)

            reopened = ServiceSession(
                endpoint=endpoint,
                workspace_ref="python-service-smoke",
                mode="open",
            )
            assert len(reopened.node_find("User", {"name": "Ada"})) == 1
            assert (root / "python-service-smoke.bin").exists()

            check_create_or_open_and_missing_workspace(endpoint, root)

            # Creating at storage format version 1 runs the recorded migration
            # in the service before the workspace is served.
            versioned = ServiceSession(
                endpoint=endpoint,
                workspace_ref="python-service-versioned",
                mode="create",
                format_version=1,
            )
            versioned.model_create("Note", "noteId", [])
            log = root / "python-service-versioned.bin.migrations.jsonl"
            statuses = [
                json.loads(line)["status"] for line in log.read_text().splitlines()
            ]
            assert statuses == ["started", "verified"]
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)


if __name__ == "__main__":
    main()
