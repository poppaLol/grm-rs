//! The bounded path match of the in-memory executor, which a select runs on:
//! the same paths in the same order as the unbounded match, a bound on the
//! paths at every step, filters applied while matching, and an early stop.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use grm_rs::backend::{BoundedPaths, PathBounds};
use grm_rs::dsl::{
    ColumnValue, Direction, GraphQuery, HopMatch, KernelValue, MatchClause, NodeMatch, QueryRow,
    Return, ReturnColumn, VarId,
};
use grm_rs::{GraphBackend, GraphTx, InMemoryBackend, Result, StoredNode, StoredRel};
use serde_json::json;

const A: VarId = VarId(0);
const AB: VarId = VarId(1);
const B: VarId = VarId(2);
const BC: VarId = VarId(3);
const C: VarId = VarId(4);

/// Three layers of `width` nodes labelled A, B and C, every node linked to
/// every node of the next layer: `width` paths reach A, `width` squared
/// reach B and `width` cubed reach C. Each node's `k` is its place in its
/// layer, and so is each link's `k` the place of the node it ends at.
async fn layers(width: usize) -> Result<InMemoryBackend> {
    let backend = InMemoryBackend::new();
    let mut tx = backend.begin_tx().await?;
    let mut ids = Vec::new();
    for label in ["A", "B", "C"] {
        let mut layer = Vec::new();
        for k in 0..width {
            let props = BTreeMap::from([("k".to_string(), json!(k))]);
            layer.push(tx.create_node(vec![label.into()], props).await?.id);
        }
        ids.push(layer);
    }
    for (index, rel_type) in ["AB", "BC"].into_iter().enumerate() {
        for &from in &ids[index] {
            for (k, &to) in ids[index + 1].iter().enumerate() {
                let props = BTreeMap::from([("k".to_string(), json!(k))]);
                tx.create_relationship(from, to, rel_type, props).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(backend)
}

fn node(var: VarId, label: &'static [&'static str]) -> MatchClause {
    MatchClause::Node(NodeMatch {
        var,
        labels: label,
        id_filter: None,
        property_filters: vec![],
    })
}

fn hop(
    start: VarId,
    rel_type: &'static str,
    rel_var: VarId,
    end: VarId,
    end_labels: &'static [&'static str],
) -> MatchClause {
    MatchClause::Hop(HopMatch {
        start,
        rel_type: Some(rel_type),
        rel_var,
        dir: Direction::Out,
        end,
        end_labels,
    })
}

/// `hops` steps from A: none, to B, or to B and on to C.
fn query(hops: usize) -> GraphQuery {
    let mut matches = vec![node(A, &["A"])];
    if hops >= 1 {
        matches.push(hop(A, "AB", AB, B, &["B"]));
        matches.push(node(B, &["B"]));
    }
    if hops >= 2 {
        matches.push(hop(B, "BC", BC, C, &["C"]));
        matches.push(node(C, &["C"]));
    }
    GraphQuery {
        matches,
        where_: vec![],
        ret: Return::Row(vec![ReturnColumn {
            var: A,
            value: ColumnValue::Id,
            name: None,
        }]),
        limit: None,
        offset: None,
    }
}

/// The ids a path bound, in variable order.
fn ids(rows: &[QueryRow]) -> Vec<Vec<i64>> {
    rows.iter()
        .map(|row| {
            row.values
                .values()
                .map(|value| match value {
                    KernelValue::Node(node) => node.id,
                    KernelValue::Rel(rel) => rel.id,
                    other => panic!("a path binds nodes and relationships, not {other:?}"),
                })
                .collect()
        })
        .collect()
}

async fn bounded(
    backend: &InMemoryBackend,
    query: &GraphQuery,
    bounds: PathBounds<'_>,
) -> Result<BoundedPaths> {
    let mut tx = backend.begin_tx().await?;
    let matched = tx.execute_graph_paths_bounded(query, bounds).await?;
    tx.commit().await?;
    Ok(matched)
}

async fn matched(
    backend: &InMemoryBackend,
    query: &GraphQuery,
    bounds: PathBounds<'_>,
) -> Result<Vec<Vec<i64>>> {
    match bounded(backend, query, bounds).await? {
        BoundedPaths::Matched(paths) => Ok(ids(&paths.rows)),
        BoundedPaths::TooMany { step } => panic!("too many paths at step {step}"),
    }
}

async fn too_many_at(
    backend: &InMemoryBackend,
    query: &GraphQuery,
    bounds: PathBounds<'_>,
) -> Result<usize> {
    match bounded(backend, query, bounds).await? {
        BoundedPaths::Matched(paths) => panic!("matched {} paths", paths.rows.len()),
        BoundedPaths::TooMany { step } => Ok(step),
    }
}

async fn unbounded(backend: &InMemoryBackend, query: &GraphQuery) -> Result<Vec<Vec<i64>>> {
    let mut tx = backend.begin_tx().await?;
    let paths = tx.execute_graph_paths(query).await?;
    tx.commit().await?;
    Ok(ids(&paths.rows))
}

fn at_most(max_paths: usize) -> PathBounds<'static> {
    PathBounds {
        max_paths: Some(max_paths),
        ..Default::default()
    }
}

#[tokio::test]
async fn with_no_bounds_it_returns_the_paths_of_the_unbounded_match_in_its_order() -> Result<()> {
    let backend = layers(4).await?;
    for (hops, paths) in [(0, 4), (1, 16), (2, 64)] {
        let query = query(hops);
        let expected = unbounded(&backend, &query).await?;
        assert_eq!(expected.len(), paths);
        assert_eq!(
            matched(&backend, &query, PathBounds::default()).await?,
            expected,
            "{hops} hops"
        );
        // A bound that is not reached changes nothing.
        assert_eq!(
            matched(&backend, &query, at_most(paths)).await?,
            expected,
            "{hops} hops"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_bound_holds_at_every_step_and_names_the_step_that_broke_it() -> Result<()> {
    // 4 roots, 16 paths to B, 64 paths to C.
    let backend = layers(4).await?;
    let two_hops = query(2);

    // Exactly at the bound succeeds; one path over fails.
    assert_eq!(matched(&backend, &two_hops, at_most(64)).await?.len(), 64);
    assert_eq!(too_many_at(&backend, &two_hops, at_most(63)).await?, 2);
    // The step reported is the first one found over the bound. Paths are
    // followed depth first, so the paths that reach C pass 16 before the
    // paths that reach B do.
    assert_eq!(too_many_at(&backend, &two_hops, at_most(16)).await?, 2);
    assert_eq!(too_many_at(&backend, &two_hops, at_most(4)).await?, 2);
    // Too many roots are refused before any is followed.
    assert_eq!(too_many_at(&backend, &two_hops, at_most(3)).await?, 0);
    assert_eq!(too_many_at(&backend, &two_hops, at_most(0)).await?, 0);

    let one_hop = query(1);
    assert_eq!(matched(&backend, &one_hop, at_most(16)).await?.len(), 16);
    assert_eq!(too_many_at(&backend, &one_hop, at_most(15)).await?, 1);

    let roots = query(0);
    assert_eq!(matched(&backend, &roots, at_most(4)).await?.len(), 4);
    assert_eq!(too_many_at(&backend, &roots, at_most(3)).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_match_over_the_bound_stops_long_before_it_has_matched_everything() -> Result<()> {
    // 20 roots, 400 paths to B, 8,000 paths to C: 8,400 steps in all.
    let backend = layers(20).await?;
    let query = query(2);
    let steps_seen = AtomicUsize::new(0);
    let count = |_: usize, _: &StoredRel, _: &StoredNode| {
        steps_seen.fetch_add(1, Ordering::Relaxed);
        true
    };
    let counting = |max_paths| PathBounds {
        max_paths,
        admit_step: Some(&count),
        ..Default::default()
    };

    assert_eq!(
        matched(&backend, &query, counting(None)).await?.len(),
        8_000
    );
    assert_eq!(steps_seen.swap(0, Ordering::Relaxed), 8_400);

    // With a bound of 50 the match is refused once 60 paths have reached C:
    // it followed the first root to its 20 B nodes and three of those on.
    assert_eq!(too_many_at(&backend, &query, counting(Some(50))).await?, 2);
    assert_eq!(steps_seen.swap(0, Ordering::Relaxed), 20 + 3 * 20);

    // A bound the roots alone break is refused before any step is taken.
    assert_eq!(too_many_at(&backend, &query, counting(Some(19))).await?, 0);
    assert_eq!(steps_seen.swap(0, Ordering::Relaxed), 0);
    Ok(())
}

#[tokio::test]
async fn filters_drop_paths_where_they_are_matched_and_dropped_paths_are_not_counted() -> Result<()>
{
    let backend = layers(4).await?;
    let query = query(2);
    let everything = unbounded(&backend, &query).await?;
    let k = |props: &BTreeMap<String, serde_json::Value>| props["k"].as_u64().unwrap();

    // Roots 0 and 1; any B; C 3 only, told by the link that reaches it.
    let admit_root = |node: &StoredNode| k(&node.props) < 2;
    let admit_step = |step: usize, rel: &StoredRel, end: &StoredNode| match step {
        0 => true,
        1 => k(&rel.props) == 3 && k(&end.props) == 3,
        step => panic!("a two hop match has no step {step}"),
    };
    let filtered = |max_paths| PathBounds {
        max_paths,
        admit_root: Some(&admit_root),
        admit_step: Some(&admit_step),
        ..Default::default()
    };

    // The same paths, in the same order, as filtering the whole match.
    let (a_ids, c_ids) = {
        let mut tx = backend.begin_tx().await?;
        let nodes = tx.execute_graph_paths(&query).await?.rows;
        tx.commit().await?;
        let id_of = |var: VarId, wanted: u64| {
            nodes
                .iter()
                .filter_map(|row| row.values.get(&var)?.as_node())
                .find(|node| k(&node.props) == wanted)
                .unwrap()
                .id
        };
        ([id_of(A, 0), id_of(A, 1)], id_of(C, 3))
    };
    let expected = everything
        .iter()
        .filter(|path| a_ids.contains(&path[0]) && path[4] == c_ids)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(expected.len(), 8);
    assert_eq!(matched(&backend, &query, filtered(None)).await?, expected);

    // 2 roots pass, 8 paths reach B and 8 of the 32 that could reach C pass:
    // a bound of 8 is enough although the unfiltered match is 64 paths.
    assert_eq!(
        matched(&backend, &query, filtered(Some(8))).await?,
        expected
    );
    assert_eq!(too_many_at(&backend, &query, filtered(Some(7))).await?, 1);
    Ok(())
}

#[tokio::test]
async fn enough_returns_the_first_paths_and_is_not_refused_for_the_rest() -> Result<()> {
    // 20 roots, 400 paths to B, 8,000 paths to C.
    let backend = layers(20).await?;
    let query = query(2);
    let everything = unbounded(&backend, &query).await?;
    let steps_seen = AtomicUsize::new(0);
    let count = |_: usize, _: &StoredRel, _: &StoredNode| {
        steps_seen.fetch_add(1, Ordering::Relaxed);
        true
    };
    let first = |enough, max_paths| PathBounds {
        max_paths,
        enough: Some(enough),
        admit_step: Some(&count),
        ..Default::default()
    };

    for enough in [
        0, 1, 19, 20, 21, 399, 400, 401, 7_999, 8_000, 8_001, 100_000,
    ] {
        assert_eq!(
            matched(&backend, &query, first(enough, None)).await?,
            everything[..enough.min(8_000)],
            "the first {enough}"
        );
    }

    // The first 25 paths are the 20 through the first root's first B node
    // and five through its second: one root, two B nodes and 25 C nodes
    // followed, and 60 steps looked at. A bound of 25 allows it, although
    // the whole match is 8,000 paths.
    steps_seen.store(0, Ordering::Relaxed);
    assert_eq!(
        matched(&backend, &query, first(25, Some(25))).await?,
        everything[..25]
    );
    assert_eq!(steps_seen.swap(0, Ordering::Relaxed), 20 + 2 * 20);
    // It needs 25 complete paths, so a bound of 24 refuses it.
    assert_eq!(too_many_at(&backend, &query, first(25, Some(24))).await?, 2);

    // Asking for more than there are is asking for all of them.
    assert_eq!(
        matched(&backend, &query, first(9_000, Some(8_000)))
            .await?
            .len(),
        8_000
    );
    assert_eq!(
        too_many_at(&backend, &query, first(9_000, Some(7_999))).await?,
        2
    );
    Ok(())
}
