"""Native Cypher results through the Python Neo4j sessions.

Needs a Neo4j Bolt endpoint: set NEO4J_URI, NEO4J_USER and NEO4J_PASSWORD.
"""

import asyncio
import os
import time

from grm_rs import AsyncNeo4jSession, Neo4jSession


def require_env(name: str) -> str:
    value = os.environ.get(name)
    if not value:
        raise RuntimeError(f"set {name} to run the Python Neo4j native query smoke test")
    return value


def check_rows(session: Neo4jSession, smoke_id: str) -> None:
    params = {"smoke_id": smoke_id}
    match = "MATCH (n:PyNativeSmoke {smoke_id: $smoke_id})"

    # An aggregate over no matches still has its one row, and its value.
    assert session.execute_query_rows(f"{match} RETURN count(n)", params) == [[0]]
    # No match, no rows.
    assert session.execute_query_rows(f"{match} RETURN n.name", params) == []

    session.execute_query(
        "CREATE (:PyNativeSmoke {smoke_id: $smoke_id, name: 'a', rank: 1})"
        "-[:PY_NATIVE_SMOKE {smoke_id: $smoke_id, weight: 0.5}]->"
        "(:PyNativeSmoke {smoke_id: $smoke_id, name: 'b', rank: 2})",
        params,
    )

    # execute_query still returns the number of rows.
    assert session.execute_query(f"{match} RETURN n.name", params) == 2
    assert session.execute_query(f"{match} RETURN count(n)", params) == 1

    # Scalars come back as Python values, one list per row.
    assert session.execute_query_rows(f"{match} RETURN count(n) AS total", params) == [[2]]
    assert session.execute_query_rows(
        f"{match} RETURN n.name AS name ORDER BY n.rank", params
    ) == [["a"], ["b"]]
    assert session.execute_query_rows(f"{match} RETURN avg(n.rank)", params) == [[1.5]]
    assert session.execute_query_rows(f"{match} RETURN count(n) > 1", params) == [[True]]
    assert session.execute_query_rows(f"{match} RETURN max(n.missing)", params) == [[None]]
    assert session.execute_query_rows(
        f"{match} WITH n ORDER BY n.rank "
        "RETURN {total: count(n), names: collect(n.name), none: null}",
        params,
    ) == [[{"total": 2, "names": ["a", "b"], "none": None}]]
    assert session.execute_query_rows("RETURN time('03:04:05+01:00') AS at") == [
        ["03:04:05+01:00"]
    ]
    assert session.execute_query_rows("UNWIND [-17, -16, -1, 0, 255] AS v RETURN v") == [
        [-17],
        [-16],
        [-1],
        [0],
        [255],
    ]
    assert session.execute_query_rows(f"{match} RETURN min(n.rank) - 2", params) == [[-1]]
    assert session.execute_query_rows("RETURN duration('-P1DT2H') AS took") == [["-P1DT2H"]]
    assert session.execute_query_rows("RETURN point({x: 1.0, y: 2.0}) AS place") == [
        [{"srid": 7203, "x": 1.0, "y": 2.0}]
    ]

    # A node and a relationship come back as the dicts the session returns.
    [[node]] = session.execute_query_rows(f"{match} WHERE n.name = 'a' RETURN n", params)
    assert isinstance(node["id"], int), node
    assert node["labels"] == ["PyNativeSmoke"], node
    assert node["props"] == {"smoke_id": smoke_id, "name": "a", "rank": 1}, node
    [[other_id]] = session.execute_query_rows(
        f"{match} WHERE n.name = 'b' RETURN id(n)", params
    )
    [[rel]] = session.execute_query_rows(
        "MATCH ()-[r:PY_NATIVE_SMOKE {smoke_id: $smoke_id}]->() RETURN r", params
    )
    assert isinstance(rel["id"], int), rel
    assert rel["type"] == "PY_NATIVE_SMOKE", rel
    assert rel["from"] == node["id"] and rel["to"] == other_id, rel
    assert rel["props"] == {"smoke_id": smoke_id, "weight": 0.5}, rel

    # Several columns with none named n or r have no mapping yet: the row is
    # there, with no values.
    assert session.execute_query_rows(
        f"{match} RETURN count(n) AS total, max(n.name) AS top", params
    ) == [[]]


async def check_async_rows(session: Neo4jSession, smoke_id: str) -> None:
    rows = await AsyncNeo4jSession(session).execute_query_rows(
        "MATCH (n:PyNativeSmoke {smoke_id: $smoke_id}) RETURN count(n)",
        {"smoke_id": smoke_id},
    )
    assert rows == [[2]], rows


def main() -> None:
    session = Neo4jSession(
        uri=require_env("NEO4J_URI"),
        user=require_env("NEO4J_USER"),
        password=require_env("NEO4J_PASSWORD"),
    )
    smoke_id = f"grm-python-native-smoke-{time.time_ns()}"
    try:
        check_rows(session, smoke_id)
        asyncio.run(check_async_rows(session, smoke_id))
    finally:
        session.execute_query(
            "MATCH (n:PyNativeSmoke {smoke_id: $smoke_id}) DETACH DELETE n",
            {"smoke_id": smoke_id},
        )
    print("verified native query rows through the Python Neo4j sessions")


if __name__ == "__main__":
    main()
