from typing import List, Sequence

from grm_rs import (
    AsyncNeo4jGraphSession,
    AsyncNeo4jSession,
    BatchOperation,
    FieldDefinition,
    GraphSession,
    Neo4jGraphSession,
    Neo4jSession,
    ServiceSession,
    Session,
    WorkspaceGraphSession,
)
from grm_rs.typing import NativeQueryRow, UuidValue


FIELDS: Sequence[FieldDefinition] = [
    {"name": "name", "type": "string", "required": True},
]
UUID_VALUE: UuidValue = {
    "$grm_type": "uuid",
    "value": "123e4567-e89b-12d3-a456-426614174000",
}


class TypedUser:
    __grm_id_field__ = "typedUserId"
    name: str

    def __init__(self, name: str) -> None:
        self.name = name


class TypedAuthored:
    __grm_link_name__ = "TYPED_AUTHORED"
    __grm_from_model__ = "TypedUser"
    __grm_to_model__ = "PortableUser"
    __grm_id_field__ = "typedAuthoredId"
    __grm_from_id_field__ = "from_id"
    __grm_to_id_field__ = "to_id"
    year: int

    def __init__(self, from_id: int, to_id: int, year: int) -> None:
        self.from_id = from_id
        self.to_id = to_id
        self.year = year


def use_workspace(session: WorkspaceGraphSession) -> int:
    session.model_create("User", "userId", FIELDS)
    session.model_create(TypedUser)
    node = session.node_create("User", {"name": "Ada"})
    session.node_create(TypedUser("Grace"))
    session.link_create(TypedAuthored)
    session.node_find(
        "User",
        {"name": "Ada"},
        via=[{"dir": "out", "link": "*", "model": "User"}],
        return_="end",
    )
    rows = session.select(
        "User",
        {"name": "Ada"},
        steps=[{"dir": "out", "model": "User", "edge_alias": "a", "end_alias": "u"}],
        columns=[
            {"var": "root", "field": "name"},
            {"var": "a", "name": "link"},
            {"var": "u"},
        ],
        order=[
            {"column": "root.name", "direction": "desc"},
            {"var": "u", "field": "name"},
        ],
        distinct=True,
        limit=5,
    )
    column_names: List[str] = [column["name"] for column in rows["columns"]]
    assert len(column_names) == len(rows["rows"][0]) if rows["rows"] else True
    operations: Sequence[BatchOperation] = [
        {
            "op": "node_create",
            "args": {"model": "User", "props": {"name": "Grace"}},
        }
    ]
    result = session.batch(operations)
    session.batch([], atomic=False)
    session.explain_node_find("User", {"id": node["id"]})
    session.profile_node_find("User", {"id": node["id"]})
    return result["operation_count"]


def use_portable(session: GraphSession) -> int:
    session.model_create("PortableUser", "userId", FIELDS)
    session.model_create(TypedUser, id_field="explicitTypedUserId")
    session.model_list()
    node = session.node_create("PortableUser", {"name": "Ada"})
    typed = session.node_create(TypedUser("Ada"))
    session.link_create(TypedAuthored)
    session.edge_create(TypedAuthored(typed["id"], node["id"], 2026))
    session.node_find("PortableUser", {"id": node["id"]})
    session.node_update("PortableUser", node["id"], {"name": "Grace"})
    return session.batch([])["operation_count"]


embedded = Session()
service = ServiceSession(
    endpoint="http://127.0.0.1:50051",
    workspace_ref="typing-only",
)
versioned = Session(
    autocommit=True,
    autocommit_path="typing-only.json",
    format_version=1,
    operator="ada",
)
storage_format_version: int = versioned.storage_format_version
versioned_service = ServiceSession(
    endpoint="http://127.0.0.1:50051",
    workspace_ref="typing-only",
    mode="create",
    format_version=1,
)
use_workspace(embedded)
use_workspace(service)
use_portable(service)

neo4j = Neo4jSession(uri="bolt://localhost:7687", user="neo4j", password="password")
sync_neo4j: Neo4jGraphSession = neo4j
portable_neo4j: GraphSession = neo4j
use_portable(portable_neo4j)
sync_neo4j.execute_query(
    "RETURN $payload",
    {"payload": {"items": [1, None, "typed"]}},
)
native_rows: List[NativeQueryRow] = sync_neo4j.execute_query_rows("RETURN 1 AS total")


async def use_async_neo4j(session: AsyncNeo4jGraphSession) -> int:
    await session.model_create("User", "userId", FIELDS)
    await session.model_create(TypedUser)
    await session.node_create(TypedUser("Async Ada"))
    return await session.execute_query(
        "RETURN $payload",
        {"payload": {"items": [1, None, "typed"]}},
    )


async def read_async_neo4j(session: AsyncNeo4jGraphSession) -> List[NativeQueryRow]:
    return await session.execute_query_rows("RETURN $total AS total", {"total": 1})


async_neo4j: AsyncNeo4jGraphSession = AsyncNeo4jSession(neo4j)


def use_native_typed_values(session: WorkspaceGraphSession) -> None:
    import datetime as dt
    import uuid
    from decimal import Decimal

    from grm_rs import FilterMap, PropertyInputMap, PropertyMap

    when = dt.datetime(2026, 10, 8, 6, 58, tzinfo=dt.timezone.utc)
    session.node_create(
        "Reading",
        {
            "at": when,
            "day": dt.date(2026, 10, 8),
            "amount": Decimal("7.50"),
            "key": uuid.uuid4(),
            "blob": b"grm",
            "tagged": UUID_VALUE,
        },
    )
    filters: FilterMap = {"at>=": when, "amount": Decimal("7.5")}
    session.node_find("Reading", filters, end_filters={"day": dt.date(2026, 10, 8)})
    inputs: PropertyInputMap = {"at": when}
    session.node_update("Reading", 1, inputs)
    # What a read returns can be written back as it is.
    stored: PropertyMap = session.node_find("Reading")[0]["props"]
    session.node_update("Reading", 1, stored)
    session.batch(
        [
            {
                "op": "node_create",
                "args": {"model": "Reading", "props": {"amount": Decimal("1")}},
            }
        ]
    )


idempotent_service = ServiceSession(
    endpoint="http://127.0.0.1:50051",
    workspace_ref="typing-only",
    mode="create-or-open",
)
