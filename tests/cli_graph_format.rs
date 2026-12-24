//! `format=graph` output of traversing `node.find` queries in the local CLI
//! session, checked against the table output of the same queries.

use std::collections::BTreeSet;
use std::io::Cursor;

use grm_rs::CliSession;

const PROMPT: &str = "grm(session)> ";

/// The graph from issue #152: one day, four work sessions and three projects,
/// with projects shared between sessions. Node ids are 1 for the day, 2 to 5
/// for the sessions and 6 to 8 for the projects.
const WORK_DAY: &str = "\
model.define Day dayId date:string:required
model.define WorkSession sessionId label:string:required
model.define Project projectId name:string:required
link.define DAY_HAS_SESSION Day WorkSession dayHasSessionId
link.define SESSION_WORKED_ON_PROJECT WorkSession Project workedOnId minutes:int:required
node.create Day date=2026-10-09
node.create WorkSession label=s106
node.create WorkSession label=s125
node.create WorkSession label=s128
node.create WorkSession label=s136
node.create Project name=grm-rs
node.create Project name=time-rebuilder
node.create Project name=sygnal
edge.create DAY_HAS_SESSION from=1 to=2
edge.create DAY_HAS_SESSION from=1 to=3
edge.create DAY_HAS_SESSION from=1 to=4
edge.create DAY_HAS_SESSION from=1 to=5
edge.create SESSION_WORKED_ON_PROJECT from=2 to=6 minutes=175
edge.create SESSION_WORKED_ON_PROJECT from=3 to=6 minutes=20
edge.create SESSION_WORKED_ON_PROJECT from=4 to=6 minutes=45
edge.create SESSION_WORKED_ON_PROJECT from=4 to=7 minutes=30
edge.create SESSION_WORKED_ON_PROJECT from=4 to=8 minutes=15
edge.create SESSION_WORKED_ON_PROJECT from=5 to=7 minutes=60
edge.create SESSION_WORKED_ON_PROJECT from=5 to=8 minutes=10
";

const WORK_DAY_HOPS: [&str; 2] = [
    "via=out:DAY_HAS_SESSION:WorkSession",
    "via=out:SESSION_WORKED_ON_PROJECT:Project",
];

/// Run `setup` and then `query` in a fresh local session, and return only what
/// the query printed.
async fn query_output(setup: &str, query: &str) -> String {
    let input = Cursor::new(format!("{setup}{query}\nsession.exit\n"));
    let mut session = CliSession::new(input, Vec::new());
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

/// What a `format=graph` reply says in its header and what it actually draws.
#[derive(Debug)]
struct GraphReply {
    text: String,
    header_nodes: usize,
    header_links: usize,
    drawn_nodes: BTreeSet<i64>,
    drawn_links: BTreeSet<i64>,
    link_lines: usize,
}

fn id_after_hash(text: &str) -> i64 {
    let digits = text
        .split_once('#')
        .expect("graph entry should carry an id")
        .1;
    let end = digits
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().unwrap()
}

fn parse_graph(text: String) -> GraphReply {
    let mut lines = text.lines();
    let header = lines.next().expect("graph reply should have a header");
    let counts = header
        .strip_prefix("graph: ")
        .unwrap_or_else(|| panic!("not a graph reply: {text}"));
    let (nodes, links) = counts.split_once(" nodes, ").unwrap();
    let header_nodes = nodes.parse().unwrap();
    let header_links = links.strip_suffix(" links").unwrap().parse().unwrap();

    let mut drawn_nodes = BTreeSet::new();
    let mut drawn_links = BTreeSet::new();
    let mut link_lines = 0;
    for line in lines {
        let Some((_, entry)) = line.split_once("* ") else {
            continue;
        };
        if entry.starts_with('[') {
            let (link, node) = entry.split_once(" -> (").unwrap();
            drawn_links.insert(id_after_hash(link));
            drawn_nodes.insert(id_after_hash(node));
            link_lines += 1;
        } else {
            drawn_nodes.insert(id_after_hash(entry));
        }
    }

    GraphReply {
        text,
        header_nodes,
        header_links,
        drawn_nodes,
        drawn_links,
        link_lines,
    }
}

async fn graph_reply(setup: &str, query: &str) -> GraphReply {
    parse_graph(query_output(setup, &format!("{query} format=graph")).await)
}

/// The data rows of a `format=table` reply, as trimmed cell values.
async fn table_rows(setup: &str, query: &str) -> Vec<Vec<String>> {
    let text = query_output(setup, &format!("{query} format=table")).await;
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

/// Check a graph reply against the table output of the same traversal.
///
/// The expected links are the union of `return=edge format=table` rows for
/// each leading run of hops, and the expected nodes are the endpoints of those
/// links. This holds for fixtures where every partial path can be completed.
/// The graph header and the drawn tree must both match, and each link must be
/// drawn exactly once.
async fn assert_graph_matches_tables(
    setup: &str,
    root: &str,
    hops: &[&str],
    suffix: &str,
    expected_nodes: usize,
    expected_links: usize,
) -> GraphReply {
    let mut table_nodes = BTreeSet::new();
    let mut table_links = BTreeSet::new();
    for depth in 1..=hops.len() {
        let query = format!("{root} {} return=edge", hops[..depth].join(" "));
        for row in table_rows(setup, &query).await {
            table_links.insert(row[0].parse::<i64>().unwrap());
            table_nodes.insert(row[1].parse::<i64>().unwrap());
            table_nodes.insert(row[2].parse::<i64>().unwrap());
        }
    }

    let query = format!("{root} {} {suffix}", hops.join(" "));
    let query = query.trim_end();
    let graph = graph_reply(setup, query).await;
    let shown = &graph.text;

    assert_eq!(
        (graph.header_nodes, graph.header_links),
        (expected_nodes, expected_links),
        "graph header counts for `{query}`:\n{shown}"
    );
    assert_eq!(
        graph.drawn_nodes, table_nodes,
        "nodes drawn for `{query}` should be the endpoints in the edge tables:\n{shown}"
    );
    assert_eq!(
        graph.drawn_links, table_links,
        "links drawn for `{query}` should be the rows of the edge tables:\n{shown}"
    );
    assert_eq!(
        (graph.drawn_nodes.len(), graph.drawn_links.len()),
        (expected_nodes, expected_links),
        "drawn tree for `{query}` should match its header:\n{shown}"
    );
    assert_eq!(
        graph.link_lines, expected_links,
        "each link for `{query}` should be drawn once:\n{shown}"
    );
    graph
}

#[tokio::test]
async fn two_level_fan_out_draws_every_branch() {
    let root = "node.find Day date=2026-10-09";

    // The table output the issue compares against: seven project links.
    let project_links = table_rows(
        WORK_DAY,
        &format!("{root} {} return=edge limit=100", WORK_DAY_HOPS.join(" ")),
    )
    .await;
    assert_eq!(project_links.len(), 7);

    let graph =
        assert_graph_matches_tables(WORK_DAY, root, &WORK_DAY_HOPS, "limit=100", 8, 11).await;

    assert_eq!(
        graph.text,
        "\
graph: 8 nodes, 11 links
* (Day#1) date=2026-10-09
|\\
| * [DAY_HAS_SESSION#1] -> (WorkSession#2) label=s106
|   * [SESSION_WORKED_ON_PROJECT#5] minutes=175 -> (Project#6) name=grm-rs
| * [DAY_HAS_SESSION#2] -> (WorkSession#3) label=s125
|   * [SESSION_WORKED_ON_PROJECT#6] minutes=20 -> (Project#6) [seen]
| * [DAY_HAS_SESSION#3] -> (WorkSession#4) label=s128
|   * [SESSION_WORKED_ON_PROJECT#7] minutes=45 -> (Project#6) [seen]
|   * [SESSION_WORKED_ON_PROJECT#8] minutes=30 -> (Project#7) name=time-rebuilder
|   * [SESSION_WORKED_ON_PROJECT#9] minutes=15 -> (Project#8) name=sygnal
| * [DAY_HAS_SESSION#4] -> (WorkSession#5) label=s136
|   * [SESSION_WORKED_ON_PROJECT#10] minutes=60 -> (Project#7) [seen]
|   * [SESSION_WORKED_ON_PROJECT#11] minutes=10 -> (Project#8) [seen]
"
    );
}

#[tokio::test]
async fn two_level_fan_out_is_the_same_graph_for_every_return_mode() {
    let root = "node.find Day date=2026-10-09";
    let end = assert_graph_matches_tables(WORK_DAY, root, &WORK_DAY_HOPS, "", 8, 11).await;

    for return_mode in ["return=root", "return=end", "return=edge"] {
        let graph =
            assert_graph_matches_tables(WORK_DAY, root, &WORK_DAY_HOPS, return_mode, 8, 11).await;
        assert_eq!(graph.text, end.text, "{return_mode}");
    }
}

#[tokio::test]
async fn limit_and_end_filters_select_the_same_entities_as_table_output() {
    let query = format!("node.find Day date=2026-10-09 {}", WORK_DAY_HOPS.join(" "));

    // limit=1 keeps the first project, as the table does, with every path to it.
    let limited_table = table_rows(WORK_DAY, &format!("{query} limit=1")).await;
    assert_eq!(limited_table, [["6", "grm-rs"]]);
    let limited = graph_reply(WORK_DAY, &format!("{query} limit=1")).await;
    assert_eq!((limited.header_nodes, limited.header_links), (5, 6));
    assert_eq!(limited.drawn_nodes, BTreeSet::from([1, 2, 3, 4, 6]));
    assert_eq!(limited.drawn_links, BTreeSet::from([1, 2, 3, 5, 6, 7]));

    // offset=1 limit=1 moves the window to the second project.
    let paged_table = table_rows(WORK_DAY, &format!("{query} offset=1 limit=1")).await;
    assert_eq!(paged_table, [["7", "time-rebuilder"]]);
    let paged = graph_reply(WORK_DAY, &format!("{query} offset=1 limit=1")).await;
    assert_eq!((paged.header_nodes, paged.header_links), (4, 4));
    assert_eq!(paged.drawn_nodes, BTreeSet::from([1, 4, 5, 7]));
    assert_eq!(paged.drawn_links, BTreeSet::from([3, 4, 8, 10]));

    // An end filter keeps only the paths that reach the matching project.
    let filtered_table = table_rows(WORK_DAY, &format!("{query} end.name=sygnal")).await;
    assert_eq!(filtered_table, [["8", "sygnal"]]);
    let filtered = graph_reply(WORK_DAY, &format!("{query} end.name=sygnal")).await;
    assert_eq!((filtered.header_nodes, filtered.header_links), (4, 4));
    assert_eq!(filtered.drawn_nodes, BTreeSet::from([1, 4, 5, 8]));
    assert_eq!(filtered.drawn_links, BTreeSet::from([3, 4, 9, 11]));
}

#[tokio::test]
async fn shared_destination_is_drawn_once_per_path_that_reaches_it() {
    // A diamond: one author, two posts, and one tag on both posts.
    let setup = "\
model.define Author authorId name:string:required
model.define Post postId title:string:required
model.define Tag tagId name:string:required
link.define WROTE Author Post wroteId
link.define TAGGED Post Tag taggedId
node.create Author name=Ada
node.create Post title=First
node.create Post title=Second
node.create Tag name=graphs
edge.create WROTE from=1 to=2
edge.create WROTE from=1 to=3
edge.create TAGGED from=2 to=4
edge.create TAGGED from=3 to=4
";
    let hops = ["via=out:WROTE:Post", "via=out:TAGGED:Tag"];

    // The table has the one tag; the graph shows both ways of reaching it.
    let tags = table_rows(setup, &format!("node.find Author {}", hops.join(" "))).await;
    assert_eq!(tags, [["4", "graphs"]]);

    let graph = assert_graph_matches_tables(setup, "node.find Author", &hops, "", 4, 4).await;
    assert_eq!(
        graph.text,
        "\
graph: 4 nodes, 4 links
* (Author#1) name=Ada
|\\
| * [WROTE#1] -> (Post#2) title=First
|   * [TAGGED#3] -> (Tag#4) name=graphs
| * [WROTE#2] -> (Post#3) title=Second
|   * [TAGGED#4] -> (Tag#4) [seen]
"
    );
}

#[tokio::test]
async fn shared_intermediate_node_keeps_its_onward_links() {
    // Two members lead to the same repo, which fans out to two issues.
    let setup = "\
model.define Team teamId name:string:required
model.define Member memberId name:string:required
model.define Repo repoId name:string:required
model.define Issue issueId title:string:required
link.define HAS_MEMBER Team Member hasMemberId
link.define MAINTAINS Member Repo maintainsId
link.define HAS_ISSUE Repo Issue hasIssueId
node.create Team name=core
node.create Member name=Ada
node.create Member name=Bob
node.create Repo name=grm
node.create Issue title=One
node.create Issue title=Two
edge.create HAS_MEMBER from=1 to=2
edge.create HAS_MEMBER from=1 to=3
edge.create MAINTAINS from=2 to=4
edge.create MAINTAINS from=3 to=4
edge.create HAS_ISSUE from=4 to=5
edge.create HAS_ISSUE from=4 to=6
";
    let hops = [
        "via=out:HAS_MEMBER:Member",
        "via=out:MAINTAINS:Repo",
        "via=out:HAS_ISSUE:Issue",
    ];

    let graph = assert_graph_matches_tables(setup, "node.find Team", &hops, "", 6, 6).await;

    // The repo's issues are drawn under its first appearance. Its second
    // appearance is marked as seen and does not repeat them.
    assert_eq!(
        graph.text,
        "\
graph: 6 nodes, 6 links
* (Team#1) name=core
|\\
| * [HAS_MEMBER#1] -> (Member#2) name=Ada
|   * [MAINTAINS#3] -> (Repo#4) name=grm
|     * [HAS_ISSUE#5] -> (Issue#5) title=One
|     * [HAS_ISSUE#6] -> (Issue#6) title=Two
| * [HAS_MEMBER#2] -> (Member#3) name=Bob
|   * [MAINTAINS#4] -> (Repo#4) [seen]
"
    );
}

#[tokio::test]
async fn cycle_back_to_the_root_still_draws_the_links_beyond_it() {
    // Alice and Bob know each other, and Alice also knows Cy. Three hops from
    // Alice pass back through Alice and then reach Bob again and Cy.
    let setup = "\
model.define User userId name:string:required
link.define Knows User User knowsId
node.create User name=Alice
node.create User name=Bob
node.create User name=Cy
edge.create Knows from=1 to=2
edge.create Knows from=2 to=1
edge.create Knows from=1 to=3
";
    let hops = ["via=out:Knows:User"; 3];

    let graph = graph_reply(
        setup,
        &format!("node.find User name=Alice {}", hops.join(" ")),
    )
    .await;

    assert_eq!(
        graph.text,
        "\
graph: 3 nodes, 3 links
* (User#1) name=Alice
|\\
| * [Knows#1] -> (User#2) name=Bob
|   * [Knows#2] -> (User#1) [seen]
|     * [Knows#1] -> (User#2) [seen]
|     * [Knows#3] -> (User#3) name=Cy
"
    );
    assert_eq!(graph.drawn_nodes.len(), graph.header_nodes);
    assert_eq!(graph.drawn_links.len(), graph.header_links);

    // Every Knows link is in the edge table too.
    let knows = table_rows(setup, "edge.find Knows").await;
    let knows_ids = knows
        .iter()
        .map(|row| row[0].parse::<i64>().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(graph.drawn_links, knows_ids);
}

#[tokio::test]
async fn single_path_through_a_cycle_is_drawn_to_its_end() {
    // One path that returns to its root and then leaves by a different link.
    let setup = "\
model.define User userId name:string:required
model.define City cityId name:string:required
link.define Knows User User knowsId
link.define LivesIn User City livesInId
node.create User name=Alice
node.create User name=Bob
node.create City name=Leeds
edge.create Knows from=1 to=2
edge.create Knows from=2 to=1
edge.create LivesIn from=1 to=3
";
    let hops = [
        "via=out:Knows:User",
        "via=out:Knows:User",
        "via=out:LivesIn:City",
    ];

    let graph =
        assert_graph_matches_tables(setup, "node.find User name=Alice", &hops, "", 3, 3).await;
    assert_eq!(
        graph.text,
        "\
graph: 3 nodes, 3 links
* (User#1) name=Alice
|
* [Knows#1] -> (User#2) name=Bob
|
* [Knows#2] -> (User#1) [seen]
|
* [LivesIn#3] -> (City#3) name=Leeds
"
    );
}

#[tokio::test]
async fn three_level_fan_out_draws_the_whole_tree() {
    // A binary tree three levels deep: 1 + 2 + 4 + 8 nodes and 14 links.
    let mut setup = String::from(
        "\
model.define Org orgId name:string:required
model.define Team teamId name:string:required
model.define Squad squadId name:string:required
model.define Person personId name:string:required
link.define HAS_TEAM Org Team hasTeamId
link.define HAS_SQUAD Team Squad hasSquadId
link.define HAS_PERSON Squad Person hasPersonId
node.create Org name=org
",
    );
    for team in 0..2 {
        setup.push_str(&format!("node.create Team name=team{team}\n"));
    }
    for squad in 0..4 {
        setup.push_str(&format!("node.create Squad name=squad{squad}\n"));
    }
    for person in 0..8 {
        setup.push_str(&format!("node.create Person name=person{person}\n"));
    }
    // Ids: org 1, teams 2-3, squads 4-7, people 8-15.
    for team in 0..2 {
        setup.push_str(&format!("edge.create HAS_TEAM from=1 to={}\n", 2 + team));
    }
    for squad in 0..4 {
        setup.push_str(&format!(
            "edge.create HAS_SQUAD from={} to={}\n",
            2 + squad / 2,
            4 + squad
        ));
    }
    for person in 0..8 {
        setup.push_str(&format!(
            "edge.create HAS_PERSON from={} to={}\n",
            4 + person / 2,
            8 + person
        ));
    }
    let hops = [
        "via=out:HAS_TEAM:Team",
        "via=out:HAS_SQUAD:Squad",
        "via=out:HAS_PERSON:Person",
    ];

    let people = table_rows(&setup, &format!("node.find Org {}", hops.join(" "))).await;
    assert_eq!(people.len(), 8);

    let graph = assert_graph_matches_tables(&setup, "node.find Org", &hops, "", 15, 14).await;
    assert!(!graph.text.contains("[seen]"), "{}", graph.text);

    // Each level is indented under its parent.
    let lines = graph.text.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[3..8],
        [
            "| * [HAS_TEAM#1] -> (Team#2) name=team0",
            "|   * [HAS_SQUAD#3] -> (Squad#4) name=squad0",
            "|     * [HAS_PERSON#7] -> (Person#8) name=person0",
            "|     * [HAS_PERSON#8] -> (Person#9) name=person1",
            "|   * [HAS_SQUAD#4] -> (Squad#5) name=squad1",
        ]
    );
}

#[tokio::test]
async fn each_root_draws_its_own_tree() {
    // Two authors share one post. Each root's tree is complete on its own.
    let setup = "\
model.define Author authorId name:string:required
model.define Post postId title:string:required
link.define WROTE Author Post wroteId
node.create Author name=Ada
node.create Author name=Bob
node.create Post title=Solo
node.create Post title=Shared
edge.create WROTE from=1 to=3
edge.create WROTE from=1 to=4
edge.create WROTE from=2 to=4
";
    let hops = ["via=out:WROTE:Post"];

    let graph = assert_graph_matches_tables(setup, "node.find Author", &hops, "", 4, 3).await;
    assert_eq!(
        graph.text,
        "\
graph: 4 nodes, 3 links
* (Author#1) name=Ada
|\\
| * [WROTE#1] -> (Post#3) title=Solo
| * [WROTE#2] -> (Post#4) title=Shared

* (Author#2) name=Bob
|
* [WROTE#3] -> (Post#4) title=Shared
"
    );
}

#[tokio::test]
async fn single_hop_output_is_unchanged() {
    let setup = "\
model.define User userId name:string:required
model.define Post postId title:string:required
link.define Authored User Post authoredId authoredOn:string:required
node.create User name=\"Alice Jones\"
node.create Post title=\"Hello World\"
node.create Post title=\"Draft Notes\"
node.create Post title=\"Someone Else\"
edge.create Authored from=1 to=2 authoredOn=2026-04-10
edge.create Authored from=1 to=3 authoredOn=2026-04-20
";
    let root = "node.find User name=\"Alice Jones\"";
    let hops = ["via=out:Authored:Post"];

    let graph = assert_graph_matches_tables(setup, root, &hops, "", 3, 2).await;
    assert_eq!(
        graph.text,
        "\
graph: 3 nodes, 2 links
* (User#1) name=\"Alice Jones\"
|\\
| * [Authored#1] authoredOn=2026-04-10 -> (Post#2) title=\"Hello World\"
| * [Authored#2] authoredOn=2026-04-20 -> (Post#3) title=\"Draft Notes\"
"
    );

    // One result per level renders as a straight line.
    let single = graph_reply(setup, &format!("{root} {} limit=1", hops[0])).await;
    assert_eq!(
        single.text,
        "\
graph: 2 nodes, 1 links
* (User#1) name=\"Alice Jones\"
|
* [Authored#1] authoredOn=2026-04-10 -> (Post#2) title=\"Hello World\"
"
    );
}
