//! A traversing query keeps one `'static` copy of each schema name it uses,
//! however many times it runs (issue #233).
//!
//! The engine's query types hold names as `&'static str`, so a query built at
//! run time has to leak the names it takes from the schema catalogue. Each
//! used to be leaked again by every query. These tests count the copies.
//!
//! The count is one number for the whole process. Each test defines models
//! under names of its own, so the names it adds are known exactly, and the
//! tests take turns, so a count taken before and after a query is not moved
//! by another test.

use std::io::Cursor;

use grm_rs::runtime::test_hooks::interned_query_name_count;
use grm_rs::{
    CliSession, ExplainRequest, NodeFindRequest, PredicateOp, ProfileRequest, PropertyPredicate,
    QueryRequest, SelectColumn, SelectRequest, SelectStep, SessionState, TraversalDirection,
    TraversalStepRequest,
};
use serde_json::json;
use tokio::sync::Mutex;

/// Held by each test while it runs, so that the tests take turns.
static TURN: Mutex<()> = Mutex::const_new(());

const RUNS: usize = 1_000;

/// One day, two sessions and two projects, under model, link and field names
/// that start with `prefix`.
async fn work_day(prefix: &str) -> SessionState {
    let script = "\
model.define @Day dayId @title:string:required
model.define @Session sessionId @label:string:required @rank:int:required
model.define @Project projectId @name:string:required
link.define @DAY_HAS_SESSION @Day @Session dayHasSessionId @slot:int:optional
link.define @WORKED_ON @Session @Project workedOnId @minutes:int:optional
node.create @Day @title=friday
node.create @Session @label=s106 @rank=1
node.create @Session @label=s125 @rank=2
node.create @Project @name=grm-rs
node.create @Project @name=sygnal
edge.create @DAY_HAS_SESSION from=1 to=2 @slot=1
edge.create @DAY_HAS_SESSION from=1 to=3 @slot=2
edge.create @WORKED_ON from=2 to=4 @minutes=175
edge.create @WORKED_ON from=3 to=4 @minutes=20
edge.create @WORKED_ON from=3 to=5 @minutes=15
session.exit
"
    .replace('@', prefix);
    let mut session = CliSession::new(Cursor::new(script), Vec::new());
    session.run().await.unwrap();
    let (state, _, output) = session.into_parts();
    let output = String::from_utf8(output).unwrap();
    assert!(
        !["error", "invalid", "violation"]
            .iter()
            .any(|sign| output.to_lowercase().contains(sign)),
        "setup failed:\n{output}"
    );
    state
}

fn filter(field: String, op: PredicateOp, value: serde_json::Value) -> PropertyPredicate {
    PropertyPredicate { field, op, value }
}

/// Sessions of rank 1 or more whose label is not `none`, then the projects
/// they worked on. Both root filters are ones the engine evaluates, so both
/// field names go into the engine's query.
fn traversing_find(prefix: &str) -> NodeFindRequest {
    NodeFindRequest {
        model: format!("{prefix}Session"),
        predicates: vec![
            filter(format!("{prefix}label"), PredicateOp::Ne, json!("none")),
            filter(format!("{prefix}rank"), PredicateOp::Ge, json!(1)),
        ],
        traversals: vec![TraversalStepRequest {
            direction: TraversalDirection::Out,
            edge_model: Some(format!("{prefix}WORKED_ON")),
            end_model: format!("{prefix}Project"),
        }],
        ..Default::default()
    }
}

/// The day, its sessions and their projects, with a filter the engine
/// evaluates on the root and a filter on the first edge and the last node.
fn select(prefix: &str) -> SelectRequest {
    let mut request = SelectRequest {
        model: format!("{prefix}Day"),
        predicates: vec![filter(
            format!("{prefix}title"),
            PredicateOp::Eq,
            json!("friday"),
        )],
        steps: vec![
            SelectStep::out(
                format!("{prefix}DAY_HAS_SESSION"),
                format!("{prefix}Session"),
            ),
            SelectStep::out(format!("{prefix}WORKED_ON"), format!("{prefix}Project")),
        ],
        columns: vec![
            SelectColumn::field("end1", format!("{prefix}label")),
            SelectColumn::field("end2", format!("{prefix}name")),
            SelectColumn::field("edge2", format!("{prefix}minutes")),
        ],
        ..Default::default()
    };
    request.steps[0].edge_predicates =
        vec![filter(format!("{prefix}slot"), PredicateOp::Ge, json!(1))];
    request.steps[1].end_predicates = vec![filter(
        format!("{prefix}name"),
        PredicateOp::Ne,
        json!("none"),
    )];
    request
}

#[tokio::test]
async fn a_traversing_find_adds_its_names_once_however_often_it_runs() {
    let _turn = TURN.lock().await;
    let prefix = "Fnd";
    let session = work_day(prefix).await;
    let request = traversing_find(prefix);

    let before = interned_query_name_count();
    let first = format!("{:?}", session.node_find(request.clone()).await.unwrap());
    let after_first = interned_query_name_count();
    // The two labels, the link type and the two filtered fields.
    assert_eq!(after_first - before, 5);
    assert!(
        first.contains("grm-rs") && first.contains("sygnal"),
        "{first}"
    );

    for _ in 1..RUNS {
        let again = format!("{:?}", session.node_find(request.clone()).await.unwrap());
        assert_eq!(again, first);
    }
    assert_eq!(interned_query_name_count(), after_first);

    // Explain and profile build the same engine query.
    let explained = session
        .explain(ExplainRequest {
            query: QueryRequest::NodeFind(request.clone()),
        })
        .unwrap();
    for _ in 1..RUNS {
        let again = session
            .explain(ExplainRequest {
                query: QueryRequest::NodeFind(request.clone()),
            })
            .unwrap();
        assert_eq!(again, explained);
        session
            .profile(ProfileRequest {
                query: QueryRequest::NodeFind(request.clone()),
            })
            .await
            .unwrap();
    }
    assert_eq!(interned_query_name_count(), after_first);
}

#[tokio::test]
async fn a_select_adds_its_names_once_however_often_it_runs() {
    let _turn = TURN.lock().await;
    let prefix = "Sel";
    let session = work_day(prefix).await;
    let request = select(prefix);

    let before = interned_query_name_count();
    let first = session.select(request.clone()).await.unwrap();
    let after_first = interned_query_name_count();
    // The three labels, the two link types and the filtered root field. The
    // names of the edge and end filters and of the columns never reach the
    // engine's query.
    assert_eq!(after_first - before, 6);
    assert_eq!(
        first.rows.len(),
        3,
        "one row for each project a session worked on"
    );

    for _ in 1..RUNS {
        assert_eq!(session.select(request.clone()).await.unwrap(), first);
    }
    assert_eq!(interned_query_name_count(), after_first);
}

#[tokio::test]
async fn a_second_session_with_the_same_schema_shares_the_names() {
    let _turn = TURN.lock().await;
    let prefix = "Two";
    let first = work_day(prefix).await;
    first.node_find(traversing_find(prefix)).await.unwrap();
    first.select(select(prefix)).await.unwrap();
    let after_first_session = interned_query_name_count();

    let second = work_day(prefix).await;
    second.node_find(traversing_find(prefix)).await.unwrap();
    second.select(select(prefix)).await.unwrap();
    assert_eq!(interned_query_name_count(), after_first_session);
}

/// A name a request makes up is refused before it is kept: only names in the
/// schema are, so a client cannot grow the process by asking.
#[tokio::test]
async fn a_refused_query_keeps_none_of_the_names_the_request_made_up() {
    let _turn = TURN.lock().await;
    let prefix = "Bad";
    let session = work_day(prefix).await;
    // The names of the schema itself are kept by these two.
    session.node_find(traversing_find(prefix)).await.unwrap();
    session.select(select(prefix)).await.unwrap();
    let before = interned_query_name_count();

    for run in 0..RUNS {
        let made_up = format!("{prefix}madeUp{run}");

        let mut find = traversing_find(prefix);
        find.predicates
            .push(filter(made_up.clone(), PredicateOp::Eq, json!("x")));
        let refused = session.node_find(find).await.unwrap_err().to_string();
        assert!(
            refused.contains(&format!("unknown field '{made_up}'")),
            "{refused}"
        );

        let mut find = traversing_find(prefix);
        find.traversals[0].end_model = made_up.clone();
        session.node_find(find).await.unwrap_err();

        let mut find = traversing_find(prefix);
        find.traversals[0].edge_model = Some(made_up.clone());
        session.node_find(find.clone()).await.unwrap_err();
        session
            .explain(ExplainRequest {
                query: QueryRequest::NodeFind(find),
            })
            .unwrap_err();

        let mut find = traversing_find(prefix);
        find.model = made_up.clone();
        session.node_find(find).await.unwrap_err();

        let mut request = select(prefix);
        request
            .predicates
            .push(filter(made_up.clone(), PredicateOp::Eq, json!("x")));
        let refused = session.select(request).await.unwrap_err().to_string();
        assert!(
            refused.contains(&format!("unknown field '{made_up}'")),
            "{refused}"
        );

        let mut request = select(prefix);
        request.steps[1].end_predicates =
            vec![filter(made_up.clone(), PredicateOp::Eq, json!("x"))];
        session.select(request).await.unwrap_err();

        let mut request = select(prefix);
        request.steps[1].end_model = made_up.clone();
        session.select(request).await.unwrap_err();

        let mut request = select(prefix);
        request.steps[0].edge_model = Some(made_up.clone());
        session.select(request).await.unwrap_err();

        let mut request = select(prefix);
        request.model = made_up.clone();
        session.select(request).await.unwrap_err();

        let mut request = select(prefix);
        request.columns = vec![SelectColumn::field("root", made_up)];
        session.select(request).await.unwrap_err();
    }

    assert_eq!(interned_query_name_count(), before);
}
