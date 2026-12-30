//! Measure what a select over N paths costs, to choose
//! `DEFAULT_MAX_SELECT_PATHS`.
//!
//! Builds three layers of `width` nodes with every node linked to every node
//! of the next layer, which is `width` cubed paths, and runs one select of
//! three small columns over all of them with the bound removed.
//!
//! ```text
//! /usr/bin/time -l cargo run --release --example select_cost -- 100 sorted
//! ```
//!
//! The second argument is `build` (build the graph only, for the memory the
//! graph itself takes), `plain` (match and project), `sorted` (also order by
//! two columns) or `distinct` (also drop repeated rows; none repeat). The
//! peak memory is the "maximum resident set size" `time -l` prints.

use std::time::Instant;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest, OrderDirection, SelectColumn, SelectOrder, SelectRequest, SelectStep,
    SessionState,
};
use serde_json::json;

#[tokio::main(flavor = "current_thread")]
async fn main() -> grm_rs::Result<()> {
    let mut args = std::env::args().skip(1);
    let width: usize = args
        .next()
        .and_then(|width| width.parse().ok())
        .expect("usage: select_cost <width> <build|plain|sorted|distinct>");
    let mode = args.next().unwrap_or_else(|| "sorted".into());

    let field = |name: &str| FieldSpec {
        name: name.to_string(),
        value_type: FieldValueType::Int,
        required: false,
    };
    let mut session = SessionState::new();
    session.set_max_select_paths(usize::MAX);
    for model in ["A", "B", "C"] {
        session.define_node(DefineNodeRequest {
            name: model.into(),
            id_field: format!("{}Id", model.to_lowercase()),
            fields: vec![field("k")],
        })?;
    }
    for (name, from, to) in [("AB", "A", "B"), ("BC", "B", "C")] {
        session.define_edge(DefineEdgeRequest {
            name: name.into(),
            from_model: from.into(),
            to_model: to.into(),
            id_field: format!("{}Id", name.to_lowercase()),
            fields: vec![field("w")],
        })?;
    }
    let started = Instant::now();
    let mut layers = Vec::new();
    for model in ["A", "B", "C"] {
        let mut layer = Vec::new();
        for k in 0..width {
            let node = session
                .node_create(NodeCreateRequest {
                    model: model.into(),
                    // Scattered, so the sort has work to do.
                    props: [("k".to_string(), json!((k * 7919) % width))].into(),
                })
                .await?;
            layer.push(node.id);
        }
        layers.push(layer);
    }
    for (index, link) in ["AB", "BC"].into_iter().enumerate() {
        for &from in &layers[index] {
            for &to in &layers[index + 1] {
                session
                    .edge_create(EdgeCreateRequest {
                        model: link.into(),
                        from,
                        to,
                        props: Default::default(),
                    })
                    .await?;
            }
        }
    }
    println!(
        "width {width}: {} nodes and {} edges built in {:?}",
        3 * width,
        2 * width * width,
        started.elapsed()
    );
    if mode == "build" {
        return Ok(());
    }

    let request = SelectRequest {
        model: "A".into(),
        steps: vec![SelectStep::out("AB", "B"), SelectStep::out("BC", "C")],
        columns: vec![
            SelectColumn::field("root", "k").named("a"),
            SelectColumn::field("end1", "k").named("b"),
            SelectColumn::field("end2", "k").named("c"),
        ],
        order: if mode == "sorted" {
            vec![
                SelectOrder::column("c", OrderDirection::Desc),
                SelectOrder::column("a", OrderDirection::Asc),
            ]
        } else {
            vec![]
        },
        distinct: mode == "distinct",
        ..Default::default()
    };
    let started = Instant::now();
    let result = session.select(request).await?;
    println!(
        "{mode} select over {} paths: {:?}",
        result.rows.len(),
        started.elapsed()
    );
    Ok(())
}
