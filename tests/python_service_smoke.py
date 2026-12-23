import json
import os
import socket
import subprocess
import time
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import cast

from grm_rs import Edge, ServiceSession, WorkspaceGraphSession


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
