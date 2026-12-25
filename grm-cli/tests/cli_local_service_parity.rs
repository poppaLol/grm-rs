//! Issue #202: the same command must behave the same in a local `grm session` and
//! in a gRPC service-mode session. Each test runs one command script through both
//! modes of the real `grm` binary, the service mode against an in-process workspace
//! service on an ephemeral loopback port, and compares what each command printed.
//!
//! The tests marked `#[ignore]` record differences that are still there because
//! removing them means choosing one mode's output format over the other's. Each
//! names the decision it waits for.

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
    // The successful creates (5, 7 and 8) confirm in each mode's own words; see
    // `write_confirmations_print_the_same_in_both_modes`.
    parity.assert_same_at(&[0, 1, 2, 3, 4, 6, 9]);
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

/// Difference 5, the open part. The local session lists `Session models:` with a
/// field count and label per model; service mode prints one `Service Schema`
/// table of kind, name, id field and endpoints for both commands.
///
/// Open decision: which listing both modes should print (the local lines, the
/// service table, or a new one that also shows fields).
#[tokio::test]
#[ignore = "open decision (#202 item 5): the format of model.list and link.list"]
async fn model_list_and_link_list_print_the_same_in_both_modes() {
    Parity::after_setup(&["model.list", "link.list"])
        .await
        .assert_same();
}

/// Difference 6. With no arguments the local session asks for the model's name,
/// id field and fields in turn; service mode answers with the usage line and then
/// reads the answers as commands.
///
/// Open decision: whether service mode should get the wizard, or the local
/// wizard should stay a local-only convenience.
#[tokio::test]
#[ignore = "open decision (#202 item 6): interactive model.define and link.define in service mode"]
async fn interactive_define_works_in_both_modes() {
    // Name, id field, one optional int field, confirm, no first instance.
    let input = "model.define\nW\nwid\nn\nint\nn\ndone\ny\nn\nmodel.show W\nsession.exit\n";
    let expected = "Model: W\nLabel: W\nId: wid (int)\nFields:\n  n: int (optional)\n";

    let local = run_raw_local_session(input);
    let local = String::from_utf8(local.stdout).unwrap();
    assert!(local.contains(expected), "local: {local}");

    let service = ServiceHarness::start().await;
    let output = service
        .run_raw_session(WORKSPACE, "create", input.to_string())
        .await;
    service.stop().await;
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains(expected), "service: {output}");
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

/// Difference 8. The local session confirms a write with a sentence
/// (`Created node S with backend id 4. sid=4.`, `Updated node S sid=1 {...}`,
/// `Deleted node S 1.`, `Model 'U' created from script.`); service mode prints the
/// row (`Node S id=4 {...}`), `Deleted node S id=1` and `Defined node model`.
///
/// Open decision: which confirmations both modes should print. Scripts may read
/// either today.
#[tokio::test]
#[ignore = "open decision (#202 item 8): the wording of write confirmations"]
async fn write_confirmations_print_the_same_in_both_modes() {
    Parity::after_setup(&[
        "model.define U uid a:string:optional",
        "link.define M S U mid",
        "node.create S when=2026-10-12",
        "node.update S 1 n=9",
        "edge.create L from=2 to=3 on=2026-10-12",
        "edge.update L 1 note=7",
        "edge.delete L 1",
        "node.delete S 4",
    ])
    .await
    .assert_same();
}

/// Difference 9. In default format the local session prints a `N nodes matched
/// model 'S'.` header (or `No nodes matched model 'S'.`) and the id under the
/// model's id-field name; service mode prints no header, nothing for no rows, and
/// `id=`. With `format=table` the local session heads the id column with the
/// id-field name and orders columns as declared; service mode uses `id`, adds a
/// `labels` column, orders columns alphabetically and prints `No results.` for no
/// rows.
///
/// Open decision: which find output both modes should print. Scripts may read
/// either today.
#[tokio::test]
#[ignore = "open decision (#202 item 9): the format of default and table find output"]
async fn find_output_prints_the_same_in_both_modes() {
    Parity::after_setup(&[
        "node.find S",
        "node.find S n=77",
        "node.find S format=table",
        "node.find S n=77 format=table",
        "edge.find L",
        "edge.find L note=77",
        "edge.find L format=table",
        "node.find S via=out:L:T return=end",
        "node.find S via=out:L:T return=edge format=table",
    ])
    .await
    .assert_same();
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

/// Found while testing #202. Service mode takes a binding where an id is expected
/// in `node.update`, `node.delete`, `edge.update`, `edge.delete` and the `from=`
/// and `to=` of `edge.find`; the local session takes one only in `edge.create` and
/// answers `node id must be an int id`.
///
/// Open decision: whether the local session should accept bindings in those
/// places too (service mode's help already documents `<id|binding>`).
#[tokio::test]
#[ignore = "open decision (#202, found in testing): bindings as ids outside edge.create"]
async fn bindings_are_accepted_as_ids_in_both_modes() {
    Parity::after_setup(&[
        "let a = node.create S when=2026-10-12",
        "let b = node.create T",
        "edge.create L from=a to=b on=2026-10-12",
        "node.update S a n=9",
        "edge.find L from=a format=jsonl",
        "edge.find L to=b format=jsonl",
        "node.find S n=9 format=jsonl",
        "node.delete T b",
    ])
    .await
    .assert_same();
}

/// Found while testing #202. The local session heads a plan with the command and
/// its target (`Current logical plan for node.find S`) and prints timing and
/// per-step metrics for a profile; service mode prints `Current logical plan for
/// node.find` and its own profile summary.
///
/// Open decision: which explain and profile text both modes should print.
#[tokio::test]
#[ignore = "open decision (#202, found in testing): the format of explain output"]
async fn explain_output_prints_the_same_in_both_modes() {
    Parity::after_setup(&[
        "session.explain node.find S n=3",
        "session.explain edge.find L note=4",
    ])
    .await
    .assert_same();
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
        run.sections[20].contains("Node S id=20"),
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
        while !seen.contains("Node S id=1") {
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

    assert!(stdout.contains("Node T id=2 {when=2026-01-02}"), "{stdout}");
    assert!(
        stdout.contains("field 'when' for model 'T' must be date"),
        "{stdout}"
    );
    assert!(
        stdout.contains("constraint violation: unknown model 'Q'"),
        "{stdout}"
    );
}
