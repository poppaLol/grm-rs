//! Issue #202: the same command must behave the same in a local `grm session` and
//! in a gRPC service-mode session. Each test runs one command script through both
//! modes of the real `grm` binary, the service mode against an in-process workspace
//! service on an ephemeral loopback port, and compares what each command printed.
//!
//! Both modes print results through `grm_rs::runtime`'s shared output code. The
//! one deliberate difference is the question-by-question define wizard, which is
//! local only; see `service_mode_refuses_a_bare_define_and_reads_on_as_commands`.

mod common;

use std::io::{Read, Write};
use std::process::Stdio;

use common::{ServiceHarness, SessionRun, run_local_session, run_raw_local_session, session_input};

const WORKSPACE: &str = "parity";

/// Two nodes of `S`, one of `T`, and one `L` edge from node 1 to node 3.
const SETUP: [&str; 7] = [
    "model.define S sid when:date:required n:int:optional name:string:optional",
    "model.define T tid label:string:optional",
    "link.define L S T lid on:date:required note:int:optional",
    "node.create S when=2026-10-09 n=3 name=alpha",
    "node.create S when=2026-10-10",
    "node.create T label=x",
    "edge.create L from=1 to=3 on=2026-10-09 note=4",
];

struct Parity {
    commands: Vec<String>,
    local: SessionRun,
    service: SessionRun,
}

impl Parity {
    /// Runs `SETUP` and then `commands` in a local session and in a service-mode
    /// session on a fresh workspace.
    async fn after_setup(commands: &[&str]) -> Self {
        let all = SETUP
            .iter()
            .chain(commands.iter())
            .copied()
            .collect::<Vec<_>>();
        Self::run(&all, SETUP.len()).await
    }

    /// Runs `commands` in both modes, keeping what the commands after the first
    /// `skip` printed.
    async fn run(commands: &[&str], skip: usize) -> Self {
        let service = ServiceHarness::start().await;
        let mut service_run = service.run_session(WORKSPACE, "create", commands).await;
        service.stop().await;
        let mut local_run = run_local_session(commands);
        service_run.sections.drain(..skip);
        local_run.sections.drain(..skip);
        Parity {
            commands: commands[skip..].iter().map(|c| c.to_string()).collect(),
            local: local_run,
            service: service_run,
        }
    }

    /// Fails unless every command printed the same in both modes.
    fn assert_same(&self) {
        self.assert_same_at(&(0..self.commands.len()).collect::<Vec<_>>());
    }

    /// Fails unless each command at `indexes` printed the same in both modes.
    fn assert_same_at(&self, indexes: &[usize]) {
        let mut differences = String::new();
        for (index, command) in indexes.iter().map(|&index| (index, &self.commands[index])) {
            let (local, service) = (&self.local.sections[index], &self.service.sections[index]);
            if local != service {
                differences.push_str(&format!(
                    "{command}\n  local:   {local:?}\n  service: {service:?}\n"
                ));
            }
        }
        assert!(
            differences.is_empty(),
            "local and service mode printed differently:\n{differences}"
        );
    }

    /// Fails unless both modes printed exactly `expected` (plus a newline) for
    /// each command, in order.
    fn assert_both_print(&self, expected: &[&str]) {
        assert_eq!(expected.len(), self.commands.len());
        for (index, command) in self.commands.iter().enumerate() {
            let want = format!("{}\n", expected[index]);
            assert_eq!(self.local.sections[index], want, "local: {command}");
            assert_eq!(self.service.sections[index], want, "service: {command}");
        }
    }
}

/// Difference 1: an update cannot assign the id, the id field or an edge's
/// endpoints. Both modes reject the command and leave the row as it was; the local
/// session used to skip those keys without a word.
#[tokio::test]
async fn updates_reject_id_and_endpoint_keys_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.update S 1 id=7 sid=9 when=2026-10-11",
        "node.update S 1 sid=9",
        "edge.update L 1 from=9 lid=3 note=5",
        "edge.update L 1 to=9",
        "edge.update L 1 lid=3",
        "node.find S format=jsonl",
        "edge.find L format=jsonl",
    ])
    .await;
    parity.assert_same();
    let errors = &parity.local.sections[..5];
    assert_eq!(
        errors,
        [
            "constraint violation: unknown field 'id' for model 'S'\n",
            "constraint violation: unknown field 'sid' for model 'S'\n",
            "constraint violation: unknown field 'from' for link 'L'\n",
            "constraint violation: unknown field 'to' for link 'L'\n",
            "constraint violation: unknown field 'lid' for link 'L'\n",
        ]
    );
    // Nothing was written by the rejected updates.
    assert!(
        parity.local.sections[5].contains(r#""value":"2026-10-09""#),
        "{}",
        parity.local.sections[5]
    );
    assert!(
        parity.local.sections[6].contains(r#""note":4"#),
        "{}",
        parity.local.sections[6]
    );
}

/// Issue #216: one mistake gets one error, whichever mode is used. When a find
/// has two mistakes, both modes report the one the engine meets first: it
/// checks the root filters, then the `end.` filters, then the `edge.` filters,
/// each in the order they were typed (an `edge.find` in the order of the field
/// names). A traversal filter without a traversal is refused in the same words,
/// and a link is called a link on create as it is on update and in a filter.
#[tokio::test]
async fn bad_filters_and_unknown_link_fields_report_the_same_error_in_both_modes() {
    let parity = Parity::after_setup(&[
        // 1. An unknown field together with a bad value: the first is reported.
        "node.find S nope=1 n=abc",
        "node.find S n=abc nope=1",
        "edge.find L nope=1 note=abc",
        "edge.find L note=abc nope=1",
        "node.find S via=out:L:T end.nope=1 edge.note=abc",
        "node.find S via=out:L:T edge.nope=1 end.label=x n=abc",
        "node.find S nope=1 via=out:L:T end.nope=1",
        "session.explain node.find S nope=1 n=abc",
        "session.profile edge.find L nope=1 note=abc",
        // A bad value alone is still reported as a bad value.
        "node.find S n=abc",
        "node.find S via=out:L:T edge.note=abc",
        // 2. A traversal filter without a traversal.
        "node.find S end.n=1",
        "node.find S edge.note=1",
        "node.find S return=root",
        // 3. A link is a link.
        "edge.create L from=1 to=3 on=2026-10-09 nope=1",
        "edge.update L 1 nope=1",
        "edge.find L nope=1",
    ])
    .await;
    parity.assert_same();
    const BAD_N: &str = "constraint violation: predicate field 'n' for model 'S' must be int: \
                         expected int value, got 'abc'\n";
    assert_eq!(
        parity.local.sections,
        [
            "constraint violation: unknown field 'nope' for model 'S'\n",
            BAD_N,
            "constraint violation: unknown field 'nope' for link 'L'\n",
            "constraint violation: unknown field 'nope' for link 'L'\n",
            "constraint violation: unknown field 'nope' for model 'T'\n",
            BAD_N,
            "constraint violation: unknown field 'nope' for model 'S'\n",
            "constraint violation: unknown field 'nope' for model 'S'\n",
            "constraint violation: unknown field 'nope' for link 'L'\n",
            BAD_N,
            "constraint violation: predicate field 'note' for link 'L' must be int: \
             expected int value, got 'abc'\n",
            "constraint violation: traversal filters require at least one traversal step\n",
            "constraint violation: traversal filters require at least one traversal step\n",
            "constraint violation: return=root|end|edge is only supported with traversal steps\n",
            "constraint violation: unknown field 'nope' for link 'L'\n",
            "constraint violation: unknown field 'nope' for link 'L'\n",
            "constraint violation: unknown field 'nope' for link 'L'\n",
        ]
    );
}

/// Issue #216: what the engine refuses before it looks at any value is
/// reported in both modes even when a value is bad as well.
#[tokio::test]
async fn a_refused_find_shape_is_reported_before_a_bad_value_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.find S end.n=1 n=abc",
        "node.find S return=root n=abc",
        "node.find S sid>1 n=abc",
        "node.find S n=abc sid>1",
        "edge.find L lid>1 note=abc",
        "edge.find L note=abc lid!=1",
        // A good id filter is not a mistake: a bad value beside it is reported.
        "node.find S sid=1 n=abc",
        "edge.find L lid=1 note=abc",
        "node.find S sid=1 n=3",
        "edge.find L lid=1 note=4",
        // An id that is not one is refused before any value is looked at.
        "node.find S sid=abc n=abc",
        "node.find S n=abc sid=abc",
        "edge.find L lid=abc note=abc",
    ])
    .await;
    parity.assert_same();
    assert_eq!(
        parity.local.sections,
        [
            "constraint violation: traversal filters require at least one traversal step\n",
            "constraint violation: return=root|end|edge is only supported with traversal steps\n",
            "constraint violation: backend id filter 'sid' only supports '='\n",
            "constraint violation: backend id filter 'sid' only supports '='\n",
            "constraint violation: special filter 'lid' only supports '='\n",
            "constraint violation: special filter 'lid' only supports '='\n",
            "constraint violation: predicate field 'n' for model 'S' must be int: \
             expected int value, got 'abc'\n",
            "constraint violation: predicate field 'note' for link 'L' must be int: \
             expected int value, got 'abc'\n",
            "1 nodes matched model 'S'.\nNode S sid=1 {n=3 name=alpha when=2026-10-09}\n",
            "1 edges matched link 'L'.\nEdge L lid=1 from=1 to=3 {note=4 on=2026-10-09}\n",
            "constraint violation: sid must be an int id\n",
            "constraint violation: sid must be an int id\n",
            "constraint violation: lid must be an int id\n",
        ]
    );
}

/// Issue #220: a quoted filter value is kept as a value. It may be empty, and
/// an operator character inside the quotes is part of the value.
#[tokio::test]
async fn quoted_filter_values_may_be_empty_or_hold_operators_in_both_modes() {
    let parity = Parity::after_setup(&[
        r#"node.create S when=2026-10-11 name="""#,
        r#"node.create S when=2026-10-12 name=">""#,
        r#"node.create S when=2026-10-13 name="a<=b""#,
        // The empty string: equal to it, and contained in every name.
        r#"node.find S name="" format=jsonl"#,
        r#"node.find S name~"" order=when:asc format=jsonl"#,
        r#"node.find S name>"" order=when:asc format=jsonl"#,
        // An operator character as the value, or inside it.
        r#"node.find S name~">" format=jsonl"#,
        r#"node.find S name=">" format=jsonl"#,
        r#"node.find S name~"<=" format=jsonl"#,
        r#"node.find S name="a<=b" format=jsonl"#,
        r#"node.find S name<"=" order=when:asc format=jsonl"#,
        r#"session.explain node.find S name~">""#,
        r#"edge.find L note>="" format=jsonl"#,
        // Without quotes these are still refused.
        "node.find S name~",
        "node.find S name~>",
    ])
    .await;
    parity.assert_same();
    let names = |section: &str| {
        section
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|row| row.get("kind").is_none_or(|kind| kind != "summary"))
            .filter_map(|row| {
                row.pointer("/props/name")
                    .and_then(|name| name.as_str().map(str::to_string))
            })
            .collect::<Vec<_>>()
    };
    let found = parity.local.sections[3..11]
        .iter()
        .map(|section| names(section))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            vec![""],
            vec!["alpha", "", ">", "a<=b"],
            vec!["alpha", ">", "a<=b"],
            vec![">"],
            vec![">"],
            vec!["a<=b"],
            vec!["a<=b"],
            // Only the empty string sorts before "=".
            vec![""],
        ],
        "{:#?}",
        &parity.local.sections[3..11]
    );
    assert!(
        parity.local.sections[13].contains("invalid query term 'name~'"),
        "{}",
        parity.local.sections[13]
    );
    assert!(
        parity.local.sections[14].contains("invalid query term 'name~>'"),
        "{}",
        parity.local.sections[14]
    );
}

/// Difference 2: an error the service answers with prints as the local session
/// prints it, without the gRPC status, details and metadata around it.
#[tokio::test]
async fn service_errors_print_as_local_errors() {
    let parity = Parity::after_setup(&[
        "node.create S n=3",
        "node.create S when=2026-10-09 zzz=1",
        "node.update S 99 when=2026-10-13",
        "node.update T 1 label=y",
        "node.delete S 99",
        "edge.create L from=1 to=99 on=2026-10-09",
        "edge.create L from=3 to=1 on=2026-10-09",
        "edge.update L 99 note=5",
        "edge.delete L 99",
        "node.find S zzz=1",
        "node.find S order=zzz:asc",
        "edge.find L zzz=1",
        "node.find S via=out:L:Missing",
        "node.find S via=in:L:T",
        "model.define S sid",
        "link.define M S Nope mid",
    ])
    .await;
    parity.assert_same();
    parity.assert_both_print(&[
        "constraint violation: missing required field 'when'",
        "constraint violation: unknown field 'zzz' for model 'S'",
        "constraint violation: node '99' was not found",
        "constraint violation: node '1' does not match model 'T'",
        "constraint violation: node '99' was not found",
        "constraint violation: to node '99' was not found",
        "constraint violation: from node '3' does not match model 'S'",
        "constraint violation: edge '99' was not found",
        "constraint violation: edge '99' was not found",
        "constraint violation: unknown field 'zzz' for model 'S'",
        "constraint violation: unknown order field 'zzz' for model 'S'",
        "constraint violation: unknown field 'zzz' for link 'L'",
        "constraint violation: unknown traversal end model 'Missing'",
        "constraint violation: link 'L' does not connect S to T in In direction",
        "constraint violation: model 'S' already exists in this session",
        "constraint violation: to model 'Nope' is not defined in this session",
    ]);
    assert!(
        parity.service.stderr.is_empty(),
        "{}",
        parity.service.stderr
    );
}

/// Difference 3: a command on a model or link the schema does not define names
/// it, in both modes. Both used to print only `not found`.
#[tokio::test]
async fn unknown_model_or_link_is_named_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.create Missing a=1",
        "let m = node.create Missing",
        "node.update Missing 1 a=1",
        "node.delete Missing 1",
        "node.find Missing",
        "session.explain node.find Missing",
        "session.profile node.find Missing",
        "edge.create Missing from=1 to=2",
        "edge.update Missing 1 a=1",
        "edge.delete Missing 1",
        "edge.find Missing",
        "session.explain edge.find Missing",
        "session.profile edge.find Missing",
        // A link name is not a model name, and the other way round.
        "node.find L",
        "edge.find S",
    ])
    .await;
    parity.assert_same();
    let model = "constraint violation: unknown model 'Missing'";
    let link = "constraint violation: unknown link 'Missing'";
    parity.assert_both_print(&[
        model,
        model,
        model,
        model,
        model,
        model,
        model,
        link,
        link,
        link,
        link,
        link,
        link,
        "constraint violation: unknown model 'L'",
        "constraint violation: unknown link 'S'",
    ]);
}

/// Difference 4: `edge.create` endpoints are read the same way in both modes: a
/// bound name resolves, an unbound name is reported as an unknown binding, and
/// other text as a bad id. A binding cannot be defined twice.
#[tokio::test]
async fn edge_create_endpoints_and_bindings_read_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "edge.create L from=nobody to=3 on=2026-10-09",
        "edge.create L from=1 to=nobody on=2026-10-09",
        "edge.create L from=1 to=1.5 on=2026-10-09",
        "edge.create L to=3 on=2026-10-09",
        "edge.create L from=1 on=2026-10-09",
        "let a = node.create S when=2026-10-12",
        "let a = node.create S when=2026-10-13",
        "let b = node.create T",
        "edge.create L from=a to=b on=2026-10-12",
        "edge.find L format=jsonl",
    ])
    .await;
    parity.assert_same();
    assert_eq!(
        [
            &parity.local.sections[0],
            &parity.local.sections[1],
            &parity.local.sections[2],
            &parity.local.sections[3],
            &parity.local.sections[4],
            &parity.local.sections[6],
        ],
        [
            "constraint violation: unknown binding 'nobody' for edge.create from\n",
            "constraint violation: unknown binding 'nobody' for edge.create to\n",
            "constraint violation: to node must be an int id\n",
            "constraint violation: edge.create requires from=<id>\n",
            "constraint violation: edge.create requires to=<id>\n",
            "constraint violation: binding 'a' is already defined\n",
        ]
    );
    // The bound endpoints were used: the new edge joins nodes 4 and 5.
    assert!(
        parity.local.sections[9].contains(r#""from":4,"id":2"#),
        "{}",
        parity.local.sections[9]
    );
}

/// Difference 5, the part with one answer: `model.show` and `link.show` work in
/// service mode and print what the local session prints, so a field's declared
/// type can be seen there.
#[tokio::test]
async fn model_show_and_link_show_print_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "model.show S",
        "link.show L",
        "model.show Missing",
        "link.show Missing",
        "model.show L",
        "model.show",
    ])
    .await;
    parity.assert_same();
    assert_eq!(
        parity.service.sections[0],
        "Model: S\nLabel: S\nId: sid (int)\nFields:\n  when: date (required)\n  \
         n: int (optional)\n  name: string (optional)\n"
    );
    assert_eq!(
        parity.service.sections[1],
        "Link: L\nType: L\nFrom: S\nTo: T\nId: lid (int)\nFields:\n  on: date (required)\n  \
         note: int (optional)\n"
    );
    assert_eq!(parity.service.sections[2], "Model 'Missing' not found.\n");
}

/// Difference 5, the listing. `model.list` lists the node models and `link.list`
/// the links, each as one table with the id field and a field count, in both
/// modes. The local session used to print `Session models:` lines and service
/// mode one combined `Service Schema` table for both commands.
#[tokio::test]
async fn model_list_and_link_list_print_the_same_in_both_modes() {
    let parity = Parity::after_setup(&["model.list", "link.list"]).await;
    parity.assert_same();
    parity.assert_both_print(&[
        "Models\n\
         +-------+----------+--------+\n\
         | model | id field | fields |\n\
         +-------+----------+--------+\n\
         | S     | sid      | 3      |\n\
         | T     | tid      | 1      |\n\
         +-------+----------+--------+",
        "Links\n\
         +------+----------+-----------+--------+\n\
         | link | id field | endpoints | fields |\n\
         +------+----------+-----------+--------+\n\
         | L    | lid      | S -> T    | 2      |\n\
         +------+----------+-----------+--------+",
    ]);

    let empty = Parity::run(&["model.list", "link.list"], 0).await;
    empty.assert_same();
    empty.assert_both_print(&["Models\n  none", "Links\n  none"]);

    // Both modes list in name order, whatever order the models were defined in.
    let unordered = Parity::after_setup(&[
        "model.define A aid",
        "link.define K T A kid",
        "model.list",
        "link.list",
    ])
    .await;
    unordered.assert_same();
    assert!(
        unordered.local.sections[2].contains("| A     | aid      | 0      |\n| S     | sid "),
        "{}",
        unordered.local.sections[2]
    );
    assert!(
        unordered.local.sections[3].contains("| K    | kid      | T -> A    | 0      |\n| L "),
        "{}",
        unordered.local.sections[3]
    );
}

/// Difference 6. With no arguments the local session asks for the model's name,
/// id field and fields in turn. That wizard is local only: service mode refuses a
/// bare `model.define` or `link.define` with one message that shows the one-line
/// form, and reads the lines after it as ordinary commands, not as answers.
#[tokio::test]
async fn service_mode_refuses_a_bare_define_and_reads_on_as_commands() {
    // Name, id field, one optional int field, confirm, no first instance.
    let input = "model.define\nW\nwid\nn\nint\nn\ndone\ny\nn\nmodel.show W\nsession.exit\n";

    // The local wizard takes the lines as its answers and defines the model.
    let local = run_raw_local_session(input);
    let local = String::from_utf8(local.stdout).unwrap();
    assert!(
        local.contains("Model: W\nLabel: W\nId: wid (int)\nFields:\n  n: int (optional)\n"),
        "local: {local}"
    );

    let commands = [
        "model.define",
        "W",
        "wid",
        "model.show W",
        "link.define",
        "model.list",
        "model.define W wid n:int:optional",
        "model.show W",
    ];
    let service = ServiceHarness::start().await;
    let run = service.run_session(WORKSPACE, "create", &commands).await;
    service.stop().await;
    assert_eq!(
        run.sections,
        [
            "constraint violation: interactive model.define is available in local mode only; \
             in service mode give it on one line: model.define <Name> <id_field> \
             [field:type:required|optional ...]\n",
            // The lines after the refusal are commands, not answers.
            "Unknown command: W\n",
            "Unknown command: wid\n",
            "Model 'W' not found.\n",
            "constraint violation: interactive link.define is available in local mode only; \
             in service mode give it on one line: link.define <Name> <from_model> <to_model> \
             <id_field> [field:type:required|optional ...]\n",
            "Models\n  none\n",
            "Defined node model W\n",
            "Model: W\nLabel: W\nId: wid (int)\nFields:\n  n: int (optional)\n",
        ]
    );
}

/// Difference 7: default and table output show a typed value as its canonical
/// text in both modes, not as the tagged JSON it is stored as. `format=jsonl`
/// keeps the tagged form, which is the machine-readable contract.
#[tokio::test]
async fn typed_values_display_as_their_canonical_text_in_both_modes() {
    let parity = Parity::run(
        &[
            "model.define E eid day:date:required at:datetime:optional cost:decimal:optional \
             span:duration:optional ref:uuid:optional raw:bytes:optional",
            "link.define R E E rid on:date:required",
            "node.create E day=2026-10-09 at=2026-10-09T10:00:00Z cost=1.5 span=PT90S \
             ref=123e4567-e89b-12d3-a456-426614174000 raw=AQID",
            "edge.create R from=1 to=1 on=2026-10-10",
            "node.update E 1 day=2026-10-11",
            "edge.update R 1 on=2026-10-12",
            "node.find E",
            "node.find E format=table",
            "edge.find R",
            "edge.find R format=table",
            "node.find E via=out:R:E format=graph",
            "node.find E format=jsonl",
            "edge.find R format=jsonl",
        ],
        4,
    )
    .await;
    let node_values = [
        "day=2026-10-11",
        "at=2026-10-09T10:00:00Z",
        "cost=1.5",
        "span=PT90S",
        "ref=123e4567-e89b-12d3-a456-426614174000",
        "raw=AQID",
    ];
    for (mode, run) in [("local", &parity.local), ("service", &parity.service)] {
        for (index, section) in run.sections[..6].iter().enumerate() {
            // Service mode has no format=graph (section 6 is its refusal).
            assert!(
                !section.contains("$grm_type"),
                "{mode} {}: {section}",
                parity.commands[index]
            );
        }
        for value in node_values {
            for index in [0, 2] {
                assert!(
                    run.sections[index].contains(value),
                    "{mode} {}: no {value} in {}",
                    parity.commands[index],
                    run.sections[index]
                );
            }
        }
        assert!(run.sections[1].contains("on=2026-10-12"), "{mode}");
        assert!(run.sections[4].contains("on=2026-10-12"), "{mode}");
        for (index, cell) in [(3, "| 2026-10-11 "), (5, "| 2026-10-12 ")] {
            assert!(
                run.sections[index].contains(cell),
                "{mode} {}: {}",
                parity.commands[index],
                run.sections[index]
            );
        }
    }
    let graph = &parity.local.sections[6];
    assert!(
        graph.contains("at=2026-10-09T10:00:00Z")
            && graph.contains("on=2026-10-12")
            && !graph.contains("$grm_type"),
        "{graph}"
    );
    // jsonl is unchanged and identical in both modes.
    assert_eq!(parity.local.sections[7], parity.service.sections[7]);
    assert_eq!(parity.local.sections[8], parity.service.sections[8]);
    assert!(
        parity.local.sections[7].contains(r#""day":{"$grm_type":"date","value":"2026-10-11"}"#),
        "{}",
        parity.local.sections[7]
    );
    assert!(
        parity.local.sections[8].contains(r#""on":{"$grm_type":"date","value":"2026-10-12"}"#),
        "{}",
        parity.local.sections[8]
    );
}

/// Difference 8. A write is confirmed the same way in both modes: a define names
/// the model, a create or update prints the row with the id under the model's
/// id-field name, and a delete names the model and id. The local session used to
/// print sentences (`Created node S with backend id 4. sid=4.`) and service mode
/// `id=` and a bare `Defined node model`.
#[tokio::test]
async fn write_confirmations_print_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "model.define U uid a:string:optional",
        "link.define M S U mid",
        "node.create S when=2026-10-12",
        "node.update S 1 n=9",
        "edge.create L from=2 to=3 on=2026-10-12",
        "edge.update L 1 note=7",
        "edge.delete L 1",
        "node.delete S 4",
    ])
    .await;
    parity.assert_same();
    parity.assert_both_print(&[
        "Defined node model U",
        "Defined edge model M",
        "Node S sid=4 {when=2026-10-12}",
        "Node S sid=1 {n=9 name=alpha when=2026-10-09}",
        "Edge L lid=2 from=2 to=3 {on=2026-10-12}",
        "Edge L lid=1 from=1 to=3 {note=7 on=2026-10-09}",
        "Deleted edge L lid=1",
        "Deleted node S sid=4",
    ]);
}

/// Difference 9. Default and table find output is the same in both modes: a
/// count line (or `No nodes matched model 'S'.`), the id under the model's
/// id-field name, and table columns in declared field order with no `labels`
/// column. Service mode used to print no count line, nothing for no rows, `id=`,
/// a `labels` column and alphabetical columns.
#[tokio::test]
async fn find_output_prints_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.find S",
        "node.find S n=77",
        "node.find S format=table",
        "node.find S n=77 format=table",
        "edge.find L",
        "edge.find L note=77",
        "edge.find L format=table",
        "node.find S via=out:L:T return=end",
        "node.find S via=out:L:T return=edge format=table",
        "node.find S via=out:*:T return=edge",
        "node.find S via=out:L:T return=root",
        "node.find S via=out:L:T end.label=zzz",
        "node.find S via=out:L:T return=edge edge.note=77",
    ])
    .await;
    parity.assert_same();
    parity.assert_both_print(&[
        "2 nodes matched model 'S'.\n\
         Node S sid=1 {n=3 name=alpha when=2026-10-09}\n\
         Node S sid=2 {when=2026-10-10}",
        "No nodes matched model 'S'.",
        "+-----+------------+---+-------+\n\
         | sid | when       | n | name  |\n\
         +-----+------------+---+-------+\n\
         | 1   | 2026-10-09 | 3 | alpha |\n\
         | 2   | 2026-10-10 |   |       |\n\
         +-----+------------+---+-------+",
        "+-----+------+---+------+\n\
         | sid | when | n | name |\n\
         +-----+------+---+------+\n\
         +-----+------+---+------+",
        "1 edges matched link 'L'.\nEdge L lid=1 from=1 to=3 {note=4 on=2026-10-09}",
        "No edges matched link 'L'.",
        "+-----+------+----+------+------------+------+\n\
         | lid | from | to | type | on         | note |\n\
         +-----+------+----+------+------------+------+\n\
         | 1   | 1    | 3  | L    | 2026-10-09 | 4    |\n\
         +-----+------+----+------+------------+------+",
        "1 nodes matched model 'T'.\nNode T tid=3 {label=x}",
        "+-----+------+----+------+------------+------+\n\
         | lid | from | to | type | on         | note |\n\
         +-----+------+----+------+------------+------+\n\
         | 1   | 1    | 3  | L    | 2026-10-09 | 4    |\n\
         +-----+------+----+------+------------+------+",
        "1 edges matched link 'L'.\nEdge L lid=1 from=1 to=3 {note=4 on=2026-10-09}",
        "1 nodes matched model 'S'.\nNode S sid=1 {n=3 name=alpha when=2026-10-09}",
        "No nodes matched model 'T'.",
        "No edges matched link 'L'.",
    ]);
}

/// `format=jsonl` find output is the same in both modes.
#[tokio::test]
async fn jsonl_find_output_is_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.find S format=jsonl",
        "node.find S when=2026-10-10 format=jsonl",
        "node.find S n>2 format=jsonl",
        "node.find S n=77 format=jsonl",
        "node.find S sid=2 format=jsonl",
        "node.find S order=when:desc limit=1 format=jsonl",
        "edge.find L format=jsonl",
        "edge.find L from=1 note>=4 format=jsonl",
        "edge.find L lid=1 format=jsonl",
        "node.find S via=out:L:T return=end format=jsonl",
        "node.find S via=out:*:T return=edge edge.note=4 format=jsonl",
        "node.find S via=out:L:T return=root end.label=x format=jsonl",
    ])
    .await;
    parity.assert_same();
    assert_eq!(parity.local.sections[0].lines().count(), 2);
    assert_eq!(parity.local.sections[3], "");
    assert_eq!(parity.local.sections[9].lines().count(), 1);
}

/// Difference 10: a command that cannot be read is rejected with the same words
/// in both modes, because both read it with the same code.
#[tokio::test]
async fn malformed_commands_are_rejected_with_the_same_words_in_both_modes() {
    let parity = Parity::after_setup(&[
        "model.define U uid a:string",
        "model.define U uid a:nope:required",
        "model.define U uid a:string:maybe",
        "model.define U",
        "link.define M S T mid bad",
        "link.define M S T mid a:nope:optional",
        "link.define M S T mid a:int:sometimes",
        "link.define M S",
        "node.update S a when=2026-10-13",
        "node.delete S zz",
        "edge.update L x note=5",
        "edge.delete L 1.5",
        "node.find S sid=x",
        "edge.find L from=x",
        "node.find S limit=x",
        "session.explain node.find S n=3 format=table",
        "session.profile node.find S n=3 format=jsonl",
        "session.explain edge.find L format=jsonl",
        "session.profile edge.find L format=table",
    ])
    .await;
    parity.assert_same();
    let no_format = "constraint violation: format= is not supported with session.explain or \
                     session.profile; introspection output is always text";
    parity.assert_both_print(&[
        "constraint violation: invalid field spec 'a:string'; expected name:type:required|optional",
        "constraint violation: invalid field type 'nope' in 'a:nope:required'; expected string, int, \
         float, bool, bytes, decimal, date, datetime, duration, or uuid",
        "constraint violation: invalid field requirement 'maybe' in 'a:string:maybe'",
        "constraint violation: usage: model.define <Name> <id_field> [field:type:required|optional ...]",
        "constraint violation: invalid field spec 'bad'; expected name:type:required|optional",
        "constraint violation: invalid field type 'nope' in 'a:nope:optional'; expected string, int, \
         float, bool, bytes, decimal, date, datetime, duration, or uuid",
        "constraint violation: invalid field requirement 'sometimes' in 'a:int:sometimes'",
        "constraint violation: usage: link.define <Name> <from_model> <to_model> <id_field> [field:type:required|optional ...]",
        "constraint violation: node id must be an int id",
        "constraint violation: node id must be an int id",
        "constraint violation: edge id must be an int id",
        "constraint violation: edge id must be an int id",
        "constraint violation: sid must be an int id",
        "constraint violation: from must be an int id",
        "constraint violation: limit must be a non-negative integer",
        no_format,
        no_format,
        no_format,
        no_format,
    ]);
}

/// Difference 11: a value that does not parse as its field's type is rejected
/// with the field, its owner, the type and the reason, in both modes and for
/// writes and filters alike. The local session used to give only the reason.
#[tokio::test]
async fn invalid_values_name_the_field_in_both_modes() {
    let parity = Parity::after_setup(&[
        "node.create S when=nope",
        "node.create S when=2026-10-12 n=abc",
        "node.update S 1 when=nope",
        "node.update S 1 n=1.5",
        "edge.create L from=1 to=3 on=bad",
        "edge.update L 1 note=x",
        "node.find S when=bad",
        "node.find S n>x",
        "edge.find L on=bad",
        "node.find S via=out:L:T edge.note=x",
        "node.find S via=out:L:T end.label=x edge.on=bad",
        "session.explain node.find S when=bad",
        "session.profile edge.find L note=x",
    ])
    .await;
    parity.assert_same();
    let date = "expected canonical date value YYYY-MM-DD";
    parity.assert_both_print(&[
        &format!("constraint violation: field 'when' for model 'S' must be date: {date}, got 'nope'"),
        "constraint violation: field 'n' for model 'S' must be int: expected int value, got 'abc'",
        &format!("constraint violation: field 'when' for model 'S' must be date: {date}, got 'nope'"),
        "constraint violation: field 'n' for model 'S' must be int: expected int value, got '1.5'",
        &format!("constraint violation: field 'on' for link 'L' must be date: {date}, got 'bad'"),
        "constraint violation: field 'note' for link 'L' must be int: expected int value, got 'x'",
        &format!("constraint violation: predicate field 'when' for model 'S' must be date: {date}, got 'bad'"),
        "constraint violation: predicate field 'n' for model 'S' must be int: expected int value, got 'x'",
        &format!("constraint violation: predicate field 'on' for link 'L' must be date: {date}, got 'bad'"),
        "constraint violation: predicate field 'note' for link 'L' must be int: expected int value, got 'x'",
        &format!("constraint violation: predicate field 'on' for link 'L' must be date: {date}, got 'bad'"),
        &format!("constraint violation: predicate field 'when' for model 'S' must be date: {date}, got 'bad'"),
        "constraint violation: predicate field 'note' for link 'L' must be int: expected int value, got 'x'",
    ]);
}

/// Found while testing #202. A binding is taken wherever an id is, in both
/// modes: `node.update`, `node.delete`, `edge.update`, `edge.delete` and the
/// `from=` and `to=` of `edge.find`, as well as `edge.create`. The local session
/// used to take one only in `edge.create` and answer `node id must be an int id`.
#[tokio::test]
async fn bindings_are_accepted_as_ids_in_both_modes() {
    let parity = Parity::after_setup(&[
        "let a = node.create S when=2026-10-12",
        "let b = node.create T",
        "edge.create L from=a to=b on=2026-10-12",
        "node.update S a n=9",
        "edge.find L from=a format=jsonl",
        "edge.find L to=b format=jsonl",
        "node.find S n=9 format=jsonl",
        "session.explain edge.find L from=a",
        "edge.find L from=a to=b",
        "edge.update L 2 note=8",
        "edge.delete L 2",
        "node.delete T b",
        "node.delete S a",
        "node.find S n=9 format=jsonl",
        // A name that is not bound is still a bad id.
        "node.update S nobody n=9",
        "edge.find L from=nobody",
    ])
    .await;
    parity.assert_same();
    let printed = &parity.local.sections;
    assert_eq!(printed[3], "Node S sid=4 {n=9 when=2026-10-12}\n");
    for index in [4, 5] {
        assert!(
            printed[index].contains(r#""from":4,"id":2"#) && printed[index].contains(r#""to":5"#),
            "{}",
            printed[index]
        );
    }
    assert_eq!(
        printed[8],
        "1 edges matched link 'L'.\nEdge L lid=2 from=4 to=5 {on=2026-10-12}\n"
    );
    assert_eq!(printed[11], "Deleted node T tid=5\n");
    assert_eq!(printed[12], "Deleted node S sid=4\n");
    assert_eq!(printed[13], "");
    assert_eq!(
        printed[14],
        "constraint violation: node id must be an int id\n"
    );
    assert_eq!(
        printed[15],
        "constraint violation: from must be an int id\n"
    );
}

/// Found while testing #202. A plan is headed with the command and its target
/// (`Current logical plan for node.find S`) in both modes; service mode used to
/// leave the target out.
#[tokio::test]
async fn explain_output_prints_the_same_in_both_modes() {
    let parity = Parity::after_setup(&[
        "session.explain node.find S n=3",
        "session.explain edge.find L note=4",
        "session.explain node.find S via=out:L:T return=end",
    ])
    .await;
    parity.assert_same();
    for (index, heading) in [
        "Current logical plan for node.find S\nPlan steps:\n  1. ",
        "Current logical plan for edge.find L\nPlan steps:\n  1. ",
        "Current logical plan for node.find S\nPlan steps:\n  1. ",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            parity.local.sections[index].starts_with(heading),
            "{}",
            parity.local.sections[index]
        );
    }
}

/// A profile prints the same in both modes apart from the time it measured: the
/// heading names the target, and the elapsed time uses the same units.
#[tokio::test]
async fn profile_output_prints_the_same_in_both_modes_apart_from_the_timing() {
    let parity = Parity::after_setup(&[
        "session.profile node.find S n=3",
        "session.profile edge.find L note=4",
    ])
    .await;
    for (index, heading) in ["Profile for node.find S\n", "Profile for edge.find L\n"]
        .iter()
        .enumerate()
    {
        let (local, service) = (
            &parity.local.sections[index],
            &parity.service.sections[index],
        );
        let (local, local_elapsed) = local.rsplit_once("Elapsed: ").unwrap();
        let (service, service_elapsed) = service.rsplit_once("Elapsed: ").unwrap();
        assert_eq!(local, service);
        assert!(local.starts_with(heading), "{local}");
        assert!(local.ends_with("Result rows: 1\n"), "{local}");
        for elapsed in [local_elapsed, service_elapsed] {
            let elapsed = elapsed.trim_end();
            assert!(
                ["us", "ms", "s"].iter().any(|unit| elapsed
                    .strip_suffix(unit)
                    .is_some_and(|number| number.parse::<f64>().is_ok())),
                "{elapsed}"
            );
        }
    }
}

/// The "Also" of #202: service mode reads the schema once and keeps it, instead
/// of reading it again before every write and filtered find.
#[tokio::test]
async fn service_mode_reads_the_schema_once_for_a_script_of_writes() {
    let mut commands = vec!["model.define S sid when:date:required n:int:optional".to_string()];
    for day in 10..30 {
        commands.push(format!("node.create S when=2026-10-{day} n={day}"));
    }
    for day in 10..20 {
        commands.push(format!("node.find S when=2026-10-{day} format=jsonl"));
    }
    let commands = commands.iter().map(String::as_str).collect::<Vec<_>>();

    let service = ServiceHarness::start().await;
    let run = service.run_session(WORKSPACE, "create", &commands).await;
    let requests = service.request_count();
    service.stop().await;

    assert!(
        run.sections[20].contains("Node S sid=20"),
        "{:?}",
        run.sections
    );
    assert_eq!(run.sections[30].lines().count(), 1, "{}", run.sections[30]);
    // One request per command, one schema read, and opening the workspace. Reading
    // the schema before each of the 30 typed commands made this more than 60.
    let allowance = 5;
    assert!(
        requests <= commands.len() + allowance,
        "{requests} requests for {} commands",
        commands.len()
    );
}

/// The kept schema does not hide a model another session defines later: a model
/// name it does not hold is looked for in a fresh read before it is reported as
/// unknown, and its fields are then typed from that read.
#[tokio::test]
async fn service_mode_sees_a_model_defined_by_another_session() {
    let service = ServiceHarness::start().await;
    let mut first = service.session_command(WORKSPACE, "create");
    let other = service.session_command(WORKSPACE, "open");

    let stdout = tokio::task::spawn_blocking(move || {
        let mut child = first
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();

        // The first session reads and keeps the schema.
        stdin
            .write_all(b"model.define S sid n:int:optional\nnode.create S n=1\n")
            .unwrap();
        stdin.flush().unwrap();
        let mut seen = String::new();
        let mut buffer = [0u8; 1024];
        while !seen.contains("Node S sid=1") {
            let read = stdout.read(&mut buffer).unwrap();
            assert!(read > 0, "first session ended early: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buffer[..read]));
        }

        // Another session defines a model the first has not seen.
        let defined = common::run_with_input(
            other,
            &session_input(&["model.define T tid when:date:required"]),
        );
        assert!(defined.status.success());

        stdin
            .write_all(
                b"node.create T when=2026-01-02\nnode.create T when=x\nnode.create Q\nsession.exit\n",
            )
            .unwrap();
        drop(stdin);
        stdout.read_to_string(&mut seen).unwrap();
        assert!(child.wait().unwrap().success());
        seen
    })
    .await
    .unwrap();
    service.stop().await;

    assert!(
        stdout.contains("Node T tid=2 {when=2026-01-02}"),
        "{stdout}"
    );
    assert!(
        stdout.contains("field 'when' for model 'T' must be date"),
        "{stdout}"
    );
    assert!(
        stdout.contains("constraint violation: unknown model 'Q'"),
        "{stdout}"
    );
}

/// `select` prints the same rows in both modes, as a table and as `jsonl`.
/// The command text is read into the typed request in the CLI in either
/// mode, and the service is sent the typed request.
#[tokio::test]
async fn select_prints_the_same_rows_in_both_modes() {
    let parity = Parity::after_setup(&[
        "edge.create L from=2 to=3 on=2026-10-11",
        "select S via=out:l=L:t=T return=root.name,label=t.label,l.note order=l.note:desc",
        "select s=S s.when>=2026-10-10 via=out:L:T return=s,edge,end.label",
        "select S via=out:L:T edge.on=2026-10-09 return=root.sid,edge.from,edge.to format=jsonl",
        "select S via=out:L:T return=end distinct=true format=jsonl",
        "select S id=2 return=root.when format=table",
        "select S via=out:L:T return=label=end.label order=label:asc limit=1 offset=1",
        "select S n>5 return=root.name",
    ])
    .await;
    parity.assert_same();
    assert_eq!(
        parity.local.sections[1],
        "\
+-----------+-------+--------+
| root.name | label | l.note |
+-----------+-------+--------+
|           | x     |        |
| alpha     | x     | 4      |
+-----------+-------+--------+
2 rows
"
    );
    assert_eq!(
        parity.local.sections[2],
        "\
+------------------------+---------------------------+-----------+
| s                      | edge                      | end.label |
+------------------------+---------------------------+-----------+
| S(2) {when=2026-10-10} | L(2) 2->3 {on=2026-10-11} | x         |
+------------------------+---------------------------+-----------+
1 row
"
    );
    assert_eq!(
        parity.local.sections[3],
        "{\"edge.from\":1,\"edge.to\":3,\"root.sid\":1}\n"
    );
    assert_eq!(
        parity.local.sections[4],
        "{\"end\":{\"id\":3,\"kind\":\"node\",\"labels\":[\"T\"],\"model\":\"T\",\"props\":{\"label\":\"x\"}}}\n"
    );
    assert!(
        parity.local.sections[5].contains("| 2026-10-10 |"),
        "{}",
        parity.local.sections[5]
    );
    assert!(
        parity.local.sections[7].ends_with("0 rows\n"),
        "{}",
        parity.local.sections[7]
    );
}

/// One mistake in a `select` gets one error, the same in both modes.
#[tokio::test]
async fn select_mistakes_get_the_same_error_in_both_modes() {
    let parity = Parity::after_setup(&[
        "select S when=nope return=root.name",
        "select S via=out:L:T x.note=1 return=root",
        "select S via=out:L:T edge.on=tomorrow return=root",
        "select S return=root.nope",
        "select S",
        "select Nope return=root",
        "select S return=root format=graph",
        "select S nope=1 when=never return=root",
        "select S via=in:L:T edge.note=many return=root",
        "select S via=out:L:Nope return=root",
        "select S via=out:a=L:a=T return=root",
        "select S via=out:L:end=T return=root",
        "select S return=root order=nope:asc",
        "select S via=out:L:T return=root.name distinct=true order=end.label:asc",
        "select S root.sid>1 return=root",
        "select S return=root limit=x",
    ])
    .await;
    parity.assert_same();
    let starts = [
        "constraint violation: predicate field 'when' for model 'S' must be date: ",
        "constraint violation: unknown name 'x' in filter 'x.note'; this select defines: root, edge1, end1, edge, end\n",
        "constraint violation: predicate field 'on' for link 'L' must be date: ",
        "constraint violation: unknown field 'nope' for model 'S'\n",
        "constraint violation: a select needs at least one column\n",
        "constraint violation: unknown model 'Nope'\n",
        "constraint violation: select format must be one of: default, table, jsonl\n",
        "constraint violation: unknown field 'nope' for model 'S'\n",
        "constraint violation: ",
        "constraint violation: unknown traversal end model 'Nope'\n",
        "constraint violation: duplicate alias 'a': each position of a select needs its own name\n",
        "constraint violation: alias 'end' is a default name",
        "constraint violation: unknown order column 'nope'",
        "constraint violation: a distinct select can only be ordered by what its rows hold",
        "constraint violation: backend id filter 'sid' only supports '='\n",
        "constraint violation: limit must be a non-negative integer\n",
    ];
    for (index, start) in starts.iter().enumerate() {
        assert!(
            parity.local.sections[index].starts_with(start),
            "{}: {}",
            parity.commands[index],
            parity.local.sections[index]
        );
    }
}
