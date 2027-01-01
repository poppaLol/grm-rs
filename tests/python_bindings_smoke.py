import json
from importlib import resources
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any, cast

import grm_rs
from grm_rs import GrmError, Session, WorkspaceGraphSession
from grm_rs.session import ServiceSession


class _ListOnlyNative:
    def model_list(self) -> list[dict[str, object]]:
        return [
            {
                "name": "ListOnly",
                "label": "ListOnly",
                "id_field": "listOnlyId",
                "id_type": "int",
                "fields": [],
            }
        ]

    def link_list(self) -> list[dict[str, object]]:
        return [
            {
                "name": "LIST_ONLY",
                "type": "LIST_ONLY",
                "from_model": "ListOnly",
                "to_model": "ListOnly",
                "id_field": "listOnlyEdgeId",
                "id_type": "int",
                "fields": [],
            }
        ]


class _FakePydanticField:
    def __init__(self, annotation: object, required: bool = True) -> None:
        self.annotation = annotation
        self._required = required

    def is_required(self) -> bool:
        return self._required


class StatementLine:
    __grm_id_field__ = "statementLineId"
    model_fields = {
        "date": _FakePydanticField(str),
        "amount": _FakePydanticField(float),
        "cleared": _FakePydanticField(bool, required=False),
    }

    def __init__(self, date: str, amount: float, cleared: bool = False) -> None:
        self.date = date
        self.amount = amount
        self.cleared = cleared
        self.dump_mode: object = None

    def model_dump(self, *, mode: str = "python") -> dict[str, object]:
        self.dump_mode = mode
        return {
            "date": self.date,
            "amount": self.amount,
            "cleared": self.cleared,
        }


class StatementTag:
    model_fields = {
        "name": _FakePydanticField(str),
    }


class UnsupportedStatementLine:
    __grm_id_field__ = "unsupportedLineId"
    model_fields = {
        "tags": _FakePydanticField(list[str]),
    }


class Authored:
    __grm_link_name__ = "TYPED_AUTHORED"
    __grm_from_model__ = "TypedUser"
    __grm_to_model__ = "TypedPost"
    __grm_id_field__ = "typedAuthoredId"
    __grm_from_id_field__ = "user_id"
    __grm_to_id_field__ = "post_id"
    year: int

    def __init__(self, user_id: int, post_id: int, year: int) -> None:
        self.user_id = user_id
        self.post_id = post_id
        self.year = year


def main() -> None:
    package_files = resources.files(grm_rs)
    assert package_files.joinpath("py.typed").is_file()
    assert package_files.joinpath("_grm_rs.pyi").is_file()

    with TemporaryDirectory() as tmpdir:
        autocommit_path = Path(tmpdir) / "session.json"
        session = Session(autocommit=True, autocommit_path=str(autocommit_path))
        assert isinstance(session, WorkspaceGraphSession)

        assert session.autocommit is True
        assert session.autocommit_format == "json"
        assert session.autocommit_path == str(autocommit_path)
        assert session.node_id_type() == "int"
        assert session.rel_id_type() == "int"

        session.model_create(
            "User",
            "userId",
            [
                {"name": "name", "type": "string", "required": True},
                {"name": "age", "type": "int", "required": False},
            ],
        )
        session.model_create(
            "Post",
            "postId",
            [
                {"name": "title", "type": "string", "required": True},
            ],
        )
        session.link_create(
            "Authored",
            "User",
            "Post",
            "authoredId",
            [
                {"name": "year", "type": "int", "required": True},
            ],
        )
        session.link_create(
            "Knows",
            "User",
            "User",
            "knowsId",
            [
                {"name": "since", "type": "int", "required": True},
            ],
        )

        assert autocommit_path.exists()
        user_model = session.model_show("User")
        assert user_model is not None
        assert user_model["id_field"] == "userId"
        assert len(session.model_list()) == 2
        authored_link = session.link_show("Authored")
        assert authored_link is not None
        assert authored_link["from_model"] == "User"
        assert len(session.link_list()) == 2

        user = session.node_create("User", {"name": "Alice", "age": 42})
        post = session.node_create("Post", {"title": "Hello"})
        edge = session.edge_create("Authored", user["id"], post["id"], {"year": 2024})
        bob = session.node_create("User", {"name": "Bob", "age": 37})
        carol = session.node_create("User", {"name": "Carol", "age": 36})
        knows_bob = session.edge_create("Knows", user["id"], bob["id"], {"since": 2020})
        knows_carol = session.edge_create("Knows", bob["id"], carol["id"], {"since": 2021})
        ordered_users = session.node_find(
            "User", {"age>": 35, "order": "age:asc", "limit": 1}
        )
        assert [node["props"]["name"] for node in ordered_users] == ["Carol"]
        assert session.edge_find("Knows", {"from": user["id"]})[0]["id"] == knows_bob["id"]

        # A read-only load sees every saved change, log included.
        same_path_reader = Session()
        same_path_reader.load_json(str(autocommit_path))
        assert len(same_path_reader.node_find("User", {"name": "Alice"})) == 1
        # A second autocommit session on the same workspace is refused while
        # the first one holds the workspace lock.
        try:
            Session(autocommit=True, autocommit_path=str(autocommit_path))
        except GrmError as exc:
            assert "workspace in use" in str(exc)
        else:
            raise AssertionError("expected the second autocommit session to be refused")

        primitive_path = Path(tmpdir) / "primitive-session.json"
        primitive_session = Session(
            autocommit=True,
            autocommit_path=str(primitive_path),
        )
        primitive_session.model_create(
            "PrimitiveEvidence",
            "evidenceId",
            [
                {"name": "event_id", "type": "uuid", "required": True},
                {"name": "amount", "type": "decimal", "required": True},
                {"name": "observed_at", "type": "datetime", "required": True},
            ],
        )
        event_id = {
            "$grm_type": "uuid",
            "value": "123e4567-e89b-12d3-a456-426614174000",
        }
        evidence = primitive_session.node_create(
            "PrimitiveEvidence",
            {
                "event_id": event_id,
                "amount": {"$grm_type": "decimal", "value": "12.5"},
                "observed_at": {
                    "$grm_type": "datetime",
                    "value": "2026-09-21T09:30:00Z",
                },
            },
        )
        updated = primitive_session.node_update(
            "PrimitiveEvidence",
            evidence["id"],
            {"amount": {"$grm_type": "decimal", "value": "13.25"}},
        )
        assert updated["props"]["amount"]["value"] == "13.25"
        assert primitive_session.node_find(
            "PrimitiveEvidence", {"event_id": event_id}
        )[0]["props"]["event_id"] == event_id
        # Close the writer first: it holds the workspace lock.
        del primitive_session
        reopened_primitives = Session(
            autocommit=True,
            autocommit_path=str(primitive_path),
        )
        assert reopened_primitives.node_find(
            "PrimitiveEvidence", {"event_id": event_id}
        )[0]["props"]["amount"]["value"] == "13.25"
        assert reopened_primitives.node_find(
            "PrimitiveEvidence", {"event_id": event_id}
        )[0]["props"]["observed_at"] == {
            "$grm_type": "datetime",
            "value": "2026-09-21T09:30:00Z",
        }

        export_path = Path(tmpdir) / "interchange.json"
        session.export_json(str(export_path))
        exported = json.loads(export_path.read_text())
        assert exported["format"] == "grm.interchange"
        assert exported["version"] == 1
        assert len(exported["schema"]["nodes"]) == 2
        assert len(exported["data"]["nodes"]) == 4
        assert len(exported["data"]["edges"]) == 3

        exported_dict = session.export_dict()
        assert exported_dict["format"] == "grm.interchange"
        assert exported_dict["data"] == exported["data"]

        import_autocommit_path = Path(tmpdir) / "imported-session.json"
        imported = Session(
            autocommit=True,
            autocommit_path=str(import_autocommit_path),
        )
        imported.import_json(str(export_path))
        assert import_autocommit_path.exists()
        assert len(imported.model_list()) == 2
        imported_user_model = imported.model_show("User")
        assert imported_user_model is not None
        assert imported_user_model["id_field"] == "userId"
        imported_authored_link = imported.link_show("Authored")
        assert imported_authored_link is not None
        assert imported_authored_link["from_model"] == "User"
        assert imported.node_find("User", {"name": "Alice"})[0]["props"]["age"] == 42
        assert imported.edge_find("Authored", {"from": user["id"]})[0]["props"]["year"] == 2024

        typed_session = Session()
        typed_session.model_create(StatementLine, id_field="explicitLineId")
        statement_model = typed_session.model_show("StatementLine")
        assert statement_model is not None
        assert statement_model["id_field"] == "explicitLineId"
        assert statement_model["fields"] == [
            {"name": "date", "type": "string", "required": True},
            {"name": "amount", "type": "float", "required": True},
            {"name": "cleared", "type": "bool", "required": False},
        ]
        line = StatementLine("2026-06-16", 12.5, True)
        typed_line = typed_session.node_create(line)
        assert typed_line["props"] == line.model_dump()
        assert line.dump_mode == "python"

        list_only_service = ServiceSession.__new__(ServiceSession)
        cast(Any, list_only_service)._native = _ListOnlyNative()
        assert list_only_service.model_show("ListOnly") is not None
        assert list_only_service.model_show("Missing") is None
        assert list_only_service.link_show("LIST_ONLY") is not None
        assert list_only_service.link_show("MISSING") is None

        typed_session.model_create(StatementTag, id_field="tagId")
        explicit_tag_model = typed_session.model_show("StatementTag")
        assert explicit_tag_model is not None
        assert explicit_tag_model["id_field"] == "tagId"

        inferred_id_session = Session()
        inferred_id_session.model_create(StatementLine)
        inferred_statement_model = inferred_id_session.model_show("StatementLine")
        assert inferred_statement_model is not None
        assert inferred_statement_model["id_field"] == "statementLineId"

        try:
            inferred_id_session.model_create(StatementTag)
            raise AssertionError("typed model creation should require id field metadata")
        except TypeError as exc:
            assert "__grm_id_field__" in str(exc)

        try:
            typed_session.model_create(UnsupportedStatementLine)
            raise AssertionError("typed model creation should reject unsupported field types")
        except TypeError as exc:
            assert "UnsupportedStatementLine.tags" in str(exc)
            assert "unsupported field type" in str(exc)

        typed_session.model_create(
            "TypedUser",
            "typedUserId",
            [{"name": "name", "type": "string", "required": True}],
        )
        typed_session.model_create(
            "TypedPost",
            "typedPostId",
            [{"name": "title", "type": "string", "required": True}],
        )
        typed_session.link_create(Authored)
        typed_user = typed_session.node_create("TypedUser", {"name": "Ada"})
        typed_post = typed_session.node_create("TypedPost", {"title": "Typed hello"})
        authored = Authored(typed_user["id"], typed_post["id"], 2026)
        typed_edge = typed_session.edge_create(authored)
        assert typed_edge["type"] == "TYPED_AUTHORED"
        assert typed_edge["from"] == typed_user["id"]
        assert typed_edge["to"] == typed_post["id"]
        assert typed_edge["props"] == {"year": 2026}

        autocommit_reloaded = Session()
        autocommit_reloaded.load_json(str(import_autocommit_path))
        assert len(autocommit_reloaded.node_find("User", {"name": "Alice"})) == 1

        batch_autocommit_path = Path(tmpdir) / "batch-session.json"
        batch_session = Session(
            autocommit=True,
            autocommit_path=str(batch_autocommit_path),
        )
        batch_result = batch_session.batch(
            [
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "BatchUser",
                        "id_field": "userId",
                        "fields": [
                            {"name": "name", "type": "string", "required": True}
                        ],
                    },
                },
                {
                    "op": "schema_define_node",
                    "args": {
                        "name": "BatchPost",
                        "id_field": "postId",
                        "fields": [
                            {"name": "title", "type": "string", "required": True}
                        ],
                    },
                },
                {
                    "op": "schema_define_edge",
                    "args": {
                        "name": "BatchAuthored",
                        "from_model": "BatchUser",
                        "to_model": "BatchPost",
                        "id_field": "authoredId",
                        "fields": [
                            {"name": "year", "type": "int", "required": True}
                        ],
                    },
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchUser",
                        "props": {"name": "Alice"},
                        "ref": "alice",
                    },
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchPost",
                        "props": {"title": "Hello"},
                        "ref": "post",
                    },
                },
                {
                    "op": "edge_create",
                    "args": {
                        "model": "BatchAuthored",
                        "from": "alice",
                        "to": "post",
                        "props": {"year": 2026},
                    },
                },
            ],
            response="detailed",
        )
        assert batch_result["applied"] is True
        assert batch_result["counts"]["node_create"]["BatchUser"] == 1
        assert batch_result["counts"]["edge_create"]["BatchAuthored"] == 1
        assert "ids" in batch_result
        batch_ids = batch_result["ids"]
        assert len(batch_ids) == 3
        assert {"alice", "post"}.issubset(
            {item.get("ref") for item in batch_ids}
        )
        assert len(batch_session.edge_find("BatchAuthored", {"year": 2026})) == 1
        assert '"Batch"' in Path(f"{batch_autocommit_path}.log").read_text()

        batch_reloaded = Session()
        batch_reloaded.load_json(str(batch_autocommit_path))
        assert len(batch_reloaded.node_find("BatchUser", {"name": "Alice"})) == 1

        failed_atomic = batch_session.batch(
            [
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchPost",
                        "props": {"title": "Atomic rollback"},
                    },
                },
                {"op": "node_create", "args": {"model": "BatchPost", "props": {}}},
            ]
        )
        assert failed_atomic["applied"] is False
        assert failed_atomic["errors"][0]["index"] == 1
        assert batch_session.node_find("BatchPost", {"title": "Atomic rollback"}) == []

        partial = batch_session.batch(
            [
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchPost",
                        "props": {"title": "Partial success"},
                    },
                },
                {"op": "node_create", "args": {"model": "BatchPost", "props": {}}},
            ],
            atomic=False,
        )
        assert partial["applied"] is False
        assert partial["counts"]["node_create"]["BatchPost"] == 1
        assert len(batch_session.node_find("BatchPost", {"title": "Partial success"})) == 1

        duplicate_ref = batch_session.batch(
            [
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchUser",
                        "props": {"name": "Duplicate one"},
                        "ref": "duplicate",
                    },
                },
                {
                    "op": "node_create",
                    "args": {
                        "model": "BatchUser",
                        "props": {"name": "Duplicate two"},
                        "ref": "duplicate",
                    },
                },
            ]
        )
        assert duplicate_ref["applied"] is False
        assert "duplicate batch ref" in duplicate_ref["errors"][0]["message"]
        assert batch_session.node_find("BatchUser", {"name": "Duplicate one"}) == []

        delete_target = batch_session.node_create("BatchPost", {"title": "Delete me"})
        rejected_delete = batch_session.batch(
            [
                {
                    "op": "node_delete",
                    "args": {"model": "BatchPost", "id": delete_target["id"]},
                }
            ]
        )
        assert rejected_delete["applied"] is False
        assert "requires allow_deletes=true" in rejected_delete["errors"][0]["message"]
        assert len(batch_session.node_find("BatchPost", {"id": delete_target["id"]})) == 1
        allowed_delete = batch_session.batch(
            [
                {
                    "op": "node_delete",
                    "args": {"model": "BatchPost", "id": delete_target["id"]},
                }
            ],
            allow_deletes=True,
        )
        assert allowed_delete["applied"] is True
        assert batch_session.node_find("BatchPost", {"id": delete_target["id"]}) == []

        non_empty = Session()
        non_empty.model_create(
            "User",
            "userId",
            [
                {"name": "name", "type": "string", "required": True},
            ],
        )
        try:
            non_empty.import_json(str(export_path))
            raise AssertionError("import_json should require an empty session")
        except GrmError as exc:
            assert "empty session" in str(exc)

        users = session.node_find("User", {"name": "Alice"})
        assert len(users) == 1
        assert users[0]["props"]["age"] == 42

        authored_posts = session.node_find(
            "User",
            {"name": "Alice"},
            via=[
                {"dir": "out", "link": "Authored", "model": "Post"},
            ],
        )
        assert len(authored_posts) == 1
        assert authored_posts[0]["id"] == post["id"]

        authored_edges = session.node_find(
            "User",
            {"name": "Alice"},
            via=[
                {"dir": "out", "link": "Authored", "model": "Post"},
            ],
            end_filters={"title": "Hello"},
            edge_filters={"year": 2024},
            return_="edge",
        )
        assert len(authored_edges) == 1
        assert authored_edges[0]["id"] == edge["id"]

        friends_of_friends = session.node_find(
            "User",
            {"name": "Alice"},
            via=[
                {"dir": "out", "link": "Knows", "model": "User"},
                {"dir": "out", "link": "Knows", "model": "User"},
            ],
        )
        assert len(friends_of_friends) == 1
        assert friends_of_friends[0]["id"] == carol["id"]

        explain = session.explain_node_find(
            "User",
            {"name": "Alice"},
            via=[
                {"dir": "out", "link": "Authored", "model": "Post"},
            ],
        )
        assert explain["command"] == "node.find"
        assert explain["target"] == "User"
        assert any("ExpandOut" in step for step in explain["plan"]["steps"])
        assert "details" in explain["plan"]
        plan_details = explain["plan"]["details"]
        assert any(
            step["kind"] == "ExpandOut"
            and step["access_path"] == "outgoing_adjacency"
            and step["index"] == "system.edge.outgoing_adjacency"
            for step in plan_details
        )
        assert "Return Node" in explain["plan"]["text"]

        indexes = session.indexes()
        index_entries = indexes.get("indexes")
        assert isinstance(index_entries, list)
        assert any(
            isinstance(index, dict) and index.get("name") == "system.node.property"
            for index in index_entries
        )

        profile = session.profile_node_find("User", {"name": "Alice"})
        assert profile["command"] == "node.find"
        assert profile["target"] == "User"
        assert profile["result_rows"] == 1
        assert isinstance(profile["elapsed"]["micros"], int)
        assert isinstance(profile["elapsed"]["display"], str)
        per_step_metrics = profile["per_step_metrics"]
        assert per_step_metrics is not None
        assert len(per_step_metrics) >= 2

        edge_profile = session.profile_edge_find("Authored", {"from": user["id"]})
        assert edge_profile["command"] == "edge.find"
        assert edge_profile["result_rows"] == 1
        assert any("RelationshipEndpointSeek" in step for step in edge_profile["plan"]["steps"])

        try:
            session.explain_node_find("User", {"format": "jsonl"})
            raise AssertionError("explain_node_find should reject unknown fields")
        except GrmError as exc:
            assert "unknown field 'format' for model 'User'" in str(exc)

        session.model_create(
            "Document",
            "documentId",
            [
                {"name": "format", "type": "string", "required": True},
            ],
        )
        session.node_create("Document", {"format": "jsonl"})
        assert len(session.node_find("Document", {"format": "jsonl"}, limit=1)) == 1

        try:
            incomplete_via = cast(Any, [{"dir": "out", "model": "Post"}])
            session.node_find("User", via=incomplete_via)
            raise AssertionError("node_find should reject incomplete traversal dicts")
        except TypeError as exc:
            assert "via entries require key 'link'" in str(exc)

        session.node_update("User", user["id"], {"age": 43})
        updated_users = session.node_find("User", {"age": 43})
        assert len(updated_users) == 1
        assert updated_users[0]["id"] == user["id"]

        edges = session.edge_find("Authored", {"from": user["id"]})
        assert len(edges) == 1
        assert edges[0]["id"] == edge["id"]

        session.edge_update("Authored", edge["id"], {"year": 2025})
        updated_edges = session.edge_find("Authored", {"year": 2025})
        assert len(updated_edges) == 1
        assert updated_edges[0]["id"] == edge["id"]

        session.edge_delete("Authored", edge["id"])
        session.edge_delete("Knows", knows_carol["id"])
        session.edge_delete("Knows", knows_bob["id"])
        assert session.edge_find("Authored") == []

        session.node_delete("Post", post["id"])
        session.node_delete("User", carol["id"])
        session.node_delete("User", bob["id"])
        session.node_delete("User", user["id"])
        assert session.node_find("User") == []

        reloaded = Session()
        reloaded.load_json(str(autocommit_path))
        assert len(reloaded.model_list()) == 3
        assert reloaded.node_find("User") == []


def check_traversal_filters_pick_matching_paths() -> None:
    """End and edge filters pick matching paths before nodes are returned.

    Session `a` links to grm-rs (45 minutes) and then sygnal (15); session `b`
    links to grm-rs (60). In each query the returned node's first path is not
    the matching one (issue #190).
    """
    session = Session()
    session.model_create(
        "WorkSession", "sessionId", [{"name": "label", "type": "string", "required": True}]
    )
    session.model_create(
        "Project", "projectId", [{"name": "name", "type": "string", "required": True}]
    )
    session.link_create(
        "WORKED_ON",
        "WorkSession",
        "Project",
        "workedOnId",
        [{"name": "minutes", "type": "int", "required": True}],
    )
    a = session.node_create("WorkSession", {"label": "a"})["id"]
    b = session.node_create("WorkSession", {"label": "b"})["id"]
    grm_rs_project = session.node_create("Project", {"name": "grm-rs"})["id"]
    sygnal = session.node_create("Project", {"name": "sygnal"})["id"]
    session.edge_create("WORKED_ON", a, grm_rs_project, {"minutes": 45})
    session.edge_create("WORKED_ON", a, sygnal, {"minutes": 15})
    session.edge_create("WORKED_ON", b, grm_rs_project, {"minutes": 60})

    via = [{"dir": "out", "link": "WORKED_ON", "model": "Project"}]

    def ids(rows: list[dict[str, Any]]) -> list[Any]:
        return [row["id"] for row in rows]

    roots = session.node_find(
        "WorkSession", via=via, end_filters={"name": "sygnal"}, return_="root"
    )
    assert ids(roots) == [a], roots

    ends = session.node_find(
        "WorkSession", via=via, edge_filters={"minutes>=": 60}, return_="end"
    )
    assert ids(ends) == [grm_rs_project], ends

    roots = session.node_find(
        "WorkSession", via=via, edge_filters={"minutes<=": 15}, return_="root"
    )
    assert ids(roots) == [a], roots

    edges = session.node_find(
        "WorkSession", via=via, end_filters={"name": "sygnal"}, return_="edge"
    )
    assert [(edge["from"], edge["to"]) for edge in edges] == [(a, sygnal)], edges

    paged = session.node_find(
        "WorkSession",
        via=via,
        edge_filters={"minutes>=": 45},
        return_="root",
        order="label:desc",
    )
    assert ids(paged) == [b, a], paged
    paged = session.node_find(
        "WorkSession",
        via=via,
        edge_filters={"minutes>=": 45},
        return_="root",
        order="label:desc",
        offset=1,
        limit=1,
    )
    assert ids(paged) == [a], paged


def check_traversal_root_filters_match_the_flat_find() -> None:
    """A filter on the starting model selects the same nodes with or without via.

    Three events are low, mid and high in every field. Event 1 links to both
    targets, event 2 to the first and event 3 to the second (issue #199).
    """

    def tagged(kind: str, value: str) -> dict[str, str]:
        return {"$grm_type": kind, "value": value}

    session = Session()
    kinds = {
        "label": "string",
        "n": "int",
        "f": "float",
        "ok": "bool",
        "raw": "bytes",
        "amt": "decimal",
        "day": "date",
        "at": "datetime",
        "dur": "duration",
        "uid": "uuid",
    }
    session.model_create(
        "Ev",
        "evId",
        [{"name": name, "type": kind, "required": True} for name, kind in kinds.items()],
    )
    session.model_create("T", "tId", [{"name": "name", "type": "string", "required": True}])
    session.link_create("HAS", "Ev", "T", "hasId", [])

    rows = [
        ("apple", 1, 1.5, False, "AQ==", "1.5", "2026-01-10", "2026-01-10T08:00:00Z", "PT30S", "1"),
        ("banana", 5, 2.5, True, "Ag==", "2.25", "2026-06-15", "2026-06-15T10:00:00Z", "PT60S", "2"),
        ("cherry", 9, 10.5, True, "Aw==", "10", "2026-12-25", "2026-12-25T23:59:59Z", "PT600S", "3"),
    ]

    def uuid_of(digit: str) -> str:
        return f"{digit * 8}-{digit * 4}-4{digit * 3}-8{digit * 3}-{digit * 12}"

    events = []
    for label, n, f, ok, raw, amt, day, at, dur, digit in rows:
        node = session.node_create(
            "Ev",
            {
                "label": label,
                "n": n,
                "f": f,
                "ok": ok,
                "raw": tagged("bytes", raw),
                "amt": tagged("decimal", amt),
                "day": tagged("date", day),
                "at": tagged("datetime", at),
                "dur": tagged("duration", dur),
                "uid": tagged("uuid", uuid_of(digit)),
            },
        )
        events.append(node["id"])
    e1, e2, e3 = events
    t1 = session.node_create("T", {"name": "t1"})["id"]
    t2 = session.node_create("T", {"name": "t2"})["id"]
    for source, target in [(e1, t1), (e1, t2), (e2, t1), (e3, t2)]:
        session.edge_create("HAS", source, target, {})

    via = [{"dir": "out", "link": "HAS", "model": "T"}]

    def ids(found: list[dict[str, Any]]) -> list[Any]:
        return [row["id"] for row in found]

    # The mid event's value of every ordered field.
    pivots = {
        "label": "banana",
        "n": 5,
        "f": 2.5,
        "raw": tagged("bytes", "Ag=="),
        "amt": tagged("decimal", "2.25"),
        "day": tagged("date", "2026-06-15"),
        "at": tagged("datetime", "2026-06-15T10:00:00Z"),
        "dur": tagged("duration", "PT60S"),
        "uid": tagged("uuid", uuid_of("2")),
    }
    cases = {
        "": [e2],
        "!": [e1, e3],
        ">": [e3],
        ">=": [e2, e3],
        "<": [e1],
        "<=": [e1, e2],
    }
    for field, pivot in pivots.items():
        for op, expected in cases.items():
            filters = {f"{field}{op}": pivot}
            flat = ids(session.node_find("Ev", filters))
            assert flat == expected, (field, op, flat)
            traversed = ids(session.node_find("Ev", filters, via=via, return_="root"))
            assert traversed == expected, (field, op, traversed)

    # Bool: event 1 is false, the others true.
    for op, expected in {">=": [e2, e3], "<": [e1]}.items():
        filters = {f"ok{op}": True}
        assert ids(session.node_find("Ev", filters)) == expected, op
        traversed = ids(session.node_find("Ev", filters, via=via, return_="root"))
        assert traversed == expected, (op, traversed)

    # Only event 3 is after June. It reaches t2, which is first reached from
    # event 1.
    late = {"day>": tagged("date", "2026-06-15")}
    ends = session.node_find("Ev", late, via=via, return_="end")
    assert ids(ends) == [t2], ends
    edges = session.node_find("Ev", late, via=via, return_="edge")
    assert [(edge["from"], edge["to"]) for edge in edges] == [(e3, t2)], edges

    # Event 2 is the only one from June on that reaches t1.
    both = session.node_find(
        "Ev",
        {"day>=": tagged("date", "2026-06-15")},
        via=via,
        end_filters={"name": "t1"},
        return_="root",
    )
    assert ids(both) == [e2], both


def check_failed_autocommit_save(autocommit_format: str) -> None:
    with TemporaryDirectory() as tmpdir:
        path = Path(tmpdir) / "session"
        log = Path(f"{path}.log")

        def open_session() -> Session:
            return Session(
                autocommit=True,
                autocommit_path=str(path),
                autocommit_format=autocommit_format,
            )

        def names(session: Session) -> list[str]:
            return sorted(node["props"]["name"] for node in session.node_find("User"))

        session = open_session()
        session.model_create(
            "User", "userId", [{"name": "name", "type": "string", "required": True}]
        )
        session.node_create("User", {"name": "Alice"})

        # A directory where the append log belongs makes the save fail.
        saved = log.read_bytes()
        log.unlink()
        log.mkdir()
        try:
            session.node_create("User", {"name": "Ghost"})
        except GrmError as exc:
            assert "autocommit failed" in str(exc)
        else:
            raise AssertionError("expected the save to fail")

        # Refused, not served from memory, until the saved state can be reloaded.
        for read in (session.model_list, session.export_dict, lambda: names(session)):
            try:
                read()
            except GrmError as exc:
                assert "could not be reloaded" in str(exc)
            else:
                raise AssertionError("expected the read to be refused")

        # A full disk also leaves part of the failed record behind.
        log.rmdir()
        log.write_bytes(saved + b'{"UpsertNode":')
        assert names(session) == ["Alice"]
        session.node_create("User", {"name": "Bob"})
        assert names(session) == ["Alice", "Bob"]
        # Close the writer first: it holds the workspace lock.
        del session
        assert names(open_session()) == ["Alice", "Bob"]


def check_storage_format_version_option(autocommit_format: str) -> None:
    with TemporaryDirectory() as tmpdir:
        path = Path(tmpdir) / "versioned"
        session = Session(
            autocommit=True,
            autocommit_path=str(path),
            autocommit_format=autocommit_format,
            format_version=1,
            operator="ada",
        )
        assert session.storage_format_version == 1
        session.model_create(
            "User", "userId", [{"name": "name", "type": "string", "required": True}]
        )
        session.node_create("User", {"name": "Alice"})
        records = [
            json.loads(line)
            for line in Path(f"{path}.migrations.jsonl").read_text().splitlines()
        ]
        assert [record["status"] for record in records] == ["started", "verified"]
        assert records[1]["operator"] == "ada"
        assert records[1]["operatorSource"] == "claimed"
        assert Path(f"{path}.format-backups", records[1]["migrationId"]).is_dir()
        del session

        # Reopening with the same version resumes it; another version is refused.
        reopened = Session(
            autocommit=True,
            autocommit_path=str(path),
            autocommit_format=autocommit_format,
            format_version=1,
        )
        assert reopened.storage_format_version == 1
        assert len(reopened.node_find("User", {"name": "Alice"})) == 1
        del reopened
        try:
            Session(
                autocommit=True,
                autocommit_path=str(path),
                autocommit_format=autocommit_format,
                format_version=0,
            )
        except GrmError as exc:
            assert "already exists in storage format version 1" in str(exc)
        else:
            raise AssertionError("expected a format version mismatch to be refused")

        # The default stays version 0, with no migration record.
        plain = Path(tmpdir) / "plain"
        plain_session = Session(
            autocommit=True,
            autocommit_path=str(plain),
            autocommit_format=autocommit_format,
        )
        assert plain_session.storage_format_version == 0
        assert not Path(f"{plain}.migrations.jsonl").exists()
        del plain_session

        for kwargs in (
            {"autocommit": True, "autocommit_path": str(Path(tmpdir) / "no-operator"), "format_version": 1},
            {"autocommit": True, "autocommit_path": str(Path(tmpdir) / "future"), "format_version": 2, "operator": "ada"},
        ):
            try:
                Session(autocommit_format=autocommit_format, **kwargs)
            except GrmError:
                pass
            else:
                raise AssertionError(f"expected {kwargs} to be refused")
        for kwargs in ({"format_version": 1, "operator": "ada"}, {"operator": "ada"}):
            try:
                Session(**kwargs)
            except TypeError:
                pass
            else:
                raise AssertionError(f"expected {kwargs} to be refused")

    # A service session can only choose a version when it creates the workspace.
    try:
        ServiceSession(
            endpoint="http://127.0.0.1:9",
            workspace_ref="never-opened",
            mode="open",
            format_version=1,
        )
    except GrmError as exc:
        assert "only be chosen when creating" in str(exc)
    else:
        raise AssertionError("expected open mode to refuse a format version")


def check_native_typed_values() -> None:
    """Python's own datetime, date, Decimal, UUID and bytes are written and
    filtered as the typed values GRM stores, in their canonical form."""
    import datetime as dt
    import uuid
    from decimal import Decimal

    def tagged(kind: str, value: str) -> dict[str, str]:
        return {"$grm_type": kind, "value": value}

    session = Session()
    session.model_create(
        "Reading",
        "readingId",
        [
            {"name": "at", "type": "datetime", "required": False},
            {"name": "day", "type": "date", "required": False},
            {"name": "amount", "type": "decimal", "required": False},
            {"name": "key", "type": "uuid", "required": False},
            {"name": "blob", "type": "bytes", "required": False},
            {"name": "ratio", "type": "float", "required": False},
            {"name": "label", "type": "string", "required": False},
        ],
    )
    plus_one = dt.timezone(dt.timedelta(hours=1))
    key = uuid.UUID("123E4567-E89B-12D3-A456-426614174000")
    created = session.node_create(
        "Reading",
        {
            # 07:58 at +01:00 is the instant 06:58 UTC.
            "at": dt.datetime(2026, 10, 8, 7, 58, tzinfo=plus_one),
            "day": dt.date(2026, 10, 8),
            "amount": Decimal("7.50"),
            "key": key,
            "blob": b"\x00\xffgrm",
        },
    )
    assert created["props"] == {
        "at": tagged("datetime", "2026-10-08T06:58:00Z"),
        "day": tagged("date", "2026-10-08"),
        "amount": tagged("decimal", "7.5"),
        "key": tagged("uuid", "123e4567-e89b-12d3-a456-426614174000"),
        "blob": tagged("bytes", "AP9ncm0="),
    }, created["props"]

    # A native value and the tagged value it maps to find the same node.
    for filters in (
        {"at": dt.datetime(2026, 10, 8, 6, 58, tzinfo=dt.timezone.utc)},
        {"at": tagged("datetime", "2026-10-08T06:58:00Z")},
        {"at>=": dt.datetime(2026, 10, 8, 7, 58, tzinfo=plus_one)},
        {"day": dt.date(2026, 10, 8)},
        {"amount": Decimal("7.5")},
        {"amount<": Decimal("7.51")},
        {"key": key},
        {"blob": b"\x00\xffgrm"},
    ):
        found = session.node_find("Reading", filters)
        assert [node["id"] for node in found] == [created["id"]], filters
    assert session.node_find(
        "Reading", {"at>": dt.datetime(2026, 10, 8, 6, 58, tzinfo=dt.timezone.utc)}
    ) == []

    # Canonical forms: microseconds keep only the digits that say something,
    # an exponent is written out, and zero has no sign.
    cases: list[tuple[str, Any, dict[str, str]]] = [
        (
            "at",
            dt.datetime(2026, 10, 8, 6, 58, 0, 120000, tzinfo=dt.timezone.utc),
            tagged("datetime", "2026-10-08T06:58:00.12Z"),
        ),
        (
            "at",
            dt.datetime(
                2026, 1, 1, 0, 30, tzinfo=dt.timezone(dt.timedelta(hours=5, minutes=30))
            ),
            tagged("datetime", "2025-12-31T19:00:00Z"),
        ),
        ("amount", Decimal("1E+3"), tagged("decimal", "1000")),
        ("amount", Decimal("-0.00"), tagged("decimal", "0")),
        ("amount", Decimal("-12.340"), tagged("decimal", "-12.34")),
        ("amount", Decimal("0.000001"), tagged("decimal", "0.000001")),
    ]
    for field, native, expected in cases:
        node = session.node_create("Reading", {field: native})
        assert node["props"][field] == expected, (native, node["props"][field])
        updated = session.node_update("Reading", node["id"], {field: native})
        assert updated["props"][field] == expected

    # Input that would need a guess is refused, and says why.
    refusals: list[tuple[Any, type[Exception], str]] = [
        (dt.datetime(2026, 10, 8, 6, 58), TypeError, "naive datetime"),
        (Decimal("NaN"), TypeError, "finite"),
        (Decimal("Infinity"), TypeError, "finite"),
        (dt.timedelta(seconds=5), TypeError, "timedelta"),
        (dt.time(6, 58, tzinfo=dt.timezone.utc), TypeError, "graph values"),
    ]
    for native, error, text in refusals:
        for call in (
            lambda value=native: session.node_create("Reading", {"at": value}),
            lambda value=native: session.node_find("Reading", {"at": value}),
        ):
            try:
                call()
            except error as exc:
                assert text in str(exc), (native, str(exc))
            else:
                raise AssertionError(f"expected {native!r} to be refused")

    # A native value is the typed value, not text: it is never re-read as the
    # field's type. A Decimal is not a float and a date is not a string.
    for field, native in (("ratio", Decimal("1.5")), ("label", dt.date(2026, 10, 8))):
        try:
            session.node_create("Reading", {field: native})
        except GrmError as exc:
            assert f"field '{field}'" in str(exc), str(exc)
        else:
            raise AssertionError(f"expected {native!r} to be refused for '{field}'")

    # The other places a value is given: batch operations and edges.
    session.link_create(
        "Follows",
        "Reading",
        "Reading",
        "followsId",
        [{"name": "since", "type": "date", "required": True}],
    )
    result = session.batch(
        [
            {
                "op": "node_create",
                "args": {
                    "model": "Reading",
                    "props": {"amount": Decimal("2.50")},
                    "ref": "a",
                },
            },
            {
                "op": "edge_create",
                "args": {
                    "model": "Follows",
                    "from": "a",
                    "to": created["id"],
                    "props": {"since": dt.date(2026, 1, 2)},
                },
            },
        ],
        response="detailed",
    )
    assert result["applied"] is True, result
    edges = session.edge_find("Follows", {"since": dt.date(2026, 1, 2)})
    assert len(edges) == 1
    assert edges[0]["props"]["since"] == tagged("date", "2026-01-02")
    edge = session.edge_create(
        "Follows", created["id"], created["id"], {"since": dt.date(2026, 3, 4)}
    )
    assert edge["props"]["since"] == tagged("date", "2026-03-04")
    assert session.explain_edge_find("Follows", {"since": dt.date(2026, 3, 4)})[
        "command"
    ] == "edge.find"
    assert session.profile_edge_find("Follows", {"since": dt.date(2026, 3, 4)})[
        "result_rows"
    ] == 1
    assert session.profile_node_find("Reading", {"amount": Decimal("2.5")})[
        "result_rows"
    ] == 1


if __name__ == "__main__":
    main()
    check_native_typed_values()
    check_traversal_filters_pick_matching_paths()
    check_traversal_root_filters_match_the_flat_find()
    check_failed_autocommit_save("json")
    check_failed_autocommit_save("binary")
    check_storage_format_version_option("json")
    check_storage_format_version_option("binary")
