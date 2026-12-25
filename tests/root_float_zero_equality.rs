//! `0.0` equals `-0.0` in an equality filter on the starting model of
//! `node.find` (issue #210).
//!
//! The first `=` filter on the starting model is answered from a property
//! index; every other filter is checked row by row. Both must agree that the
//! two zeros are one value, flat and with a traversal, for each return kind.
//! The stored value keeps its sign.

use std::io::Cursor;

const PROMPT: &str = "grm(session)> ";

/// `Z` nodes 1 to 4: `0.0`, `-0.0`, `1.5` and one with no `f`. All four have
/// `tag=a`. `T` node 5 is the target of one `HAS` link from each `Z` node, so
/// `HAS` link `n` starts at `Z` node `n`.
const ZEROS: &str = "\
model.define Z zId f:float:optional tag:string:required
model.define T tId name:string:required
link.define HAS Z T hasId
node.create Z f=0.0 tag=a
node.create Z f=-0.0 tag=a
node.create Z f=1.5 tag=a
node.create Z tag=a
node.create T name=t1
edge.create HAS from=1 to=5
edge.create HAS from=2 to=5
edge.create HAS from=3 to=5
edge.create HAS from=4 to=5
";

const VIA: &str = "via=out:HAS:T";

/// Run the setup and then `query` in a fresh local CLI session, and return
/// only what the query printed.
async fn output_of(query: &str) -> String {
    let input = Cursor::new(format!("{ZEROS}{query}\nsession.exit\n"));
    let mut session = grm_rs::CliSession::new(input, Vec::new());
    session.run().await.unwrap();
    let (_, _, output) = session.into_parts();
    let output = String::from_utf8(output).unwrap();

    let mut replies = output.split(PROMPT).collect::<Vec<_>>();
    assert_eq!(replies.pop(), Some(""), "session should end at a prompt");
    replies
        .pop()
        .expect("query should have printed a reply")
        .to_string()
}

/// The cells of each data row of the `format=table` reply to `query`.
async fn rows(query: &str) -> Vec<Vec<String>> {
    let text = output_of(&format!("{query} format=table")).await;
    text.lines()
        .filter(|line| line.starts_with('|'))
        .skip(1)
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect()
}

/// The first column (the model id) of each row, in the order printed.
async fn ids(query: &str) -> Vec<i64> {
    rows(query)
        .await
        .iter()
        .map(|row| {
            row[0]
                .parse()
                .unwrap_or_else(|_| panic!("no id in row {row:?} of {query}"))
        })
        .collect()
}

/// Check that `filter` selects the `Z` nodes `expected` as a flat find and
/// as the start of a traversal, for each return kind.
async fn assert_roots(filter: &str, expected: &[i64]) {
    assert_eq!(
        ids(&format!("node.find Z {filter}")).await,
        expected,
        "node.find Z {filter}"
    );
    assert_eq!(
        ids(&format!("node.find Z {filter} {VIA} return=root")).await,
        expected,
        "node.find Z {filter} {VIA} return=root"
    );
    // `HAS` link `n` starts at `Z` node `n`.
    assert_eq!(
        ids(&format!("node.find Z {filter} {VIA} return=edge")).await,
        expected,
        "node.find Z {filter} {VIA} return=edge"
    );
    // Every link ends at the one `T` node, which is returned once.
    let end: &[i64] = if expected.is_empty() { &[] } else { &[5] };
    assert_eq!(
        ids(&format!("node.find Z {filter} {VIA} return=end")).await,
        end,
        "node.find Z {filter} {VIA} return=end"
    );
}

#[tokio::test]
async fn positive_zero_matches_both_zeros() {
    assert_roots("f=0.0", &[1, 2]).await;
    // A float literal with no fraction is still a float.
    assert_roots("f=0", &[1, 2]).await;
}

#[tokio::test]
async fn negative_zero_matches_both_zeros() {
    assert_roots("f=-0.0", &[1, 2]).await;
    assert_roots("f=-0", &[1, 2]).await;
}

#[tokio::test]
async fn equal_and_not_equal_split_the_rows_that_have_the_field() {
    for zero in ["0.0", "-0.0"] {
        assert_roots(&format!("f={zero}"), &[1, 2]).await;
        assert_roots(&format!("f!={zero}"), &[3]).await;
    }
}

#[tokio::test]
async fn index_lookup_and_row_check_give_the_same_answer() {
    for zero in ["0.0", "-0.0"] {
        // `f` is the first `=` filter, so it is looked up in the index.
        assert_roots(&format!("f={zero} tag=a"), &[1, 2]).await;
        // `tag` is looked up in the index and `f` is checked row by row.
        assert_roots(&format!("tag=a f={zero}"), &[1, 2]).await;
        // The id is looked up and `f` is checked on that one row.
        assert_roots(&format!("id=1 f={zero}"), &[1]).await;
        assert_roots(&format!("id=2 f={zero}"), &[2]).await;
        assert_roots(&format!("id=3 f={zero}"), &[]).await;
    }
}

#[tokio::test]
async fn range_filters_agree_with_equality_on_zero() {
    for zero in ["0.0", "-0.0"] {
        assert_roots(&format!("f>={zero}"), &[1, 2, 3]).await;
        assert_roots(&format!("f<={zero}"), &[1, 2]).await;
        assert_roots(&format!("f>{zero}"), &[3]).await;
        assert_roots(&format!("f<{zero}"), &[]).await;
    }
}

#[tokio::test]
async fn an_equality_filter_on_another_float_is_unchanged() {
    assert_roots("f=1.5", &[3]).await;
    assert_roots("f=-1.5", &[]).await;
    assert_roots("f!=1.5", &[1, 2]).await;
}

#[tokio::test]
async fn a_stored_negative_zero_keeps_its_sign() {
    // Columns are the id, `f` and `tag`.
    for query in [
        "node.find Z f=0.0",
        "node.find Z f=-0.0",
        "node.find Z f<=0.0",
    ] {
        let found = rows(query).await;
        let floats = found.iter().map(|row| row[1].as_str()).collect::<Vec<_>>();
        assert_eq!(floats, ["0.0", "-0.0"], "{query}");
    }
    let json = output_of("node.find Z id=2 format=jsonl").await;
    assert!(
        json.contains("-0.0"),
        "node 2 should read back as -0.0:\n{json}"
    );
}
