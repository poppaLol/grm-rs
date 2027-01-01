use grm_rs::runtime::{KeyValueArg, QueryTerm, SessionCommand, parse_command_line};

#[test]
fn parser_preserves_quoted_values_in_node_find_terms() {
    let command = parse_command_line(
        r#"node.find User name!="Alice Jones" order=age:desc,name:asc limit=10"#,
    )
    .unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeFind {
            model_name: "User".into(),
            terms: vec![
                QueryTerm {
                    key: "name!".into(),
                    value: "Alice Jones".into(),
                },
                QueryTerm {
                    key: "order".into(),
                    value: "age:desc,name:asc".into(),
                },
                QueryTerm {
                    key: "limit".into(),
                    value: "10".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_builds_structured_node_create_assignments() {
    let command = parse_command_line(r#"node.create User name="Alice Jones" age=42"#).unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeCreate {
            binding: None,
            model_name: "User".into(),
            assignments: vec![
                KeyValueArg {
                    key: "name".into(),
                    value: "Alice Jones".into(),
                },
                KeyValueArg {
                    key: "age".into(),
                    value: "42".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_builds_bound_node_create() {
    let command = parse_command_line(r#"let alice = node.create User name="Alice Jones""#).unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeCreate {
            binding: Some("alice".into()),
            model_name: "User".into(),
            assignments: vec![KeyValueArg {
                key: "name".into(),
                value: "Alice Jones".into(),
            }],
        }
    );
}

#[test]
fn parser_builds_structured_edge_find_terms() {
    let command =
        parse_command_line("edge.find Authored from=1 year>=2024 order=year:desc,to:asc").unwrap();

    assert_eq!(
        command,
        SessionCommand::EdgeFind {
            model_name: "Authored".into(),
            terms: vec![
                QueryTerm {
                    key: "from".into(),
                    value: "1".into(),
                },
                QueryTerm {
                    key: "year>=".into(),
                    value: "2024".into(),
                },
                QueryTerm {
                    key: "order".into(),
                    value: "year:desc,to:asc".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_builds_session_explain_node_find_command() {
    let command = parse_command_line(
        r#"session.explain node.find User name="Alice Jones" via=out:Authored:Post"#,
    )
    .unwrap();

    assert_eq!(
        command,
        SessionCommand::SessionExplainNodeFind {
            model_name: "User".into(),
            terms: vec![
                QueryTerm {
                    key: "name".into(),
                    value: "Alice Jones".into(),
                },
                QueryTerm {
                    key: "via".into(),
                    value: "out:Authored:Post".into(),
                },
            ],
            verbose: false,
        }
    );
}

#[test]
fn parser_builds_session_indexes_command() {
    let command = parse_command_line("session.indexes").unwrap();
    assert!(matches!(
        command,
        SessionCommand::SessionIndexes { verbose: false }
    ));
}

#[test]
fn parser_builds_verbose_session_introspection_commands() {
    let command = parse_command_line("session.describe --verbose").unwrap();
    assert!(matches!(
        command,
        SessionCommand::SessionDescribe { verbose: true }
    ));

    let command = parse_command_line("session.indexes --verbose").unwrap();
    assert!(matches!(
        command,
        SessionCommand::SessionIndexes { verbose: true }
    ));

    let command =
        parse_command_line("session.explain --verbose node.find User name=Alice").unwrap();
    assert!(matches!(
        command,
        SessionCommand::SessionExplainNodeFind { verbose: true, .. }
    ));
}

#[test]
fn parser_builds_session_profile_edge_find_command() {
    let command =
        parse_command_line("session.profile edge.find Authored from=1 year>=2024").unwrap();

    assert_eq!(
        command,
        SessionCommand::SessionProfileEdgeFind {
            model_name: "Authored".into(),
            terms: vec![
                QueryTerm {
                    key: "from".into(),
                    value: "1".into(),
                },
                QueryTerm {
                    key: "year>=".into(),
                    value: "2024".into(),
                },
            ],
            verbose: false,
        }
    );
}

#[test]
fn parser_preserves_multi_field_order_term_as_single_query_control() {
    let command = parse_command_line("node.find User active=true order=age:desc,name:asc").unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeFind {
            model_name: "User".into(),
            terms: vec![
                QueryTerm {
                    key: "active".into(),
                    value: "true".into(),
                },
                QueryTerm {
                    key: "order".into(),
                    value: "age:desc,name:asc".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_preserves_output_format_term() {
    let command = parse_command_line("node.find User age>=21 format=jsonl").unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeFind {
            model_name: "User".into(),
            terms: vec![
                QueryTerm {
                    key: "age>=".into(),
                    value: "21".into(),
                },
                QueryTerm {
                    key: "format".into(),
                    value: "jsonl".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_builds_session_export_command() {
    let command = parse_command_line("session.export --json /tmp/grm-export.json").unwrap();

    assert_eq!(
        command,
        SessionCommand::SessionExport {
            args: vec!["--json".into(), "/tmp/grm-export.json".into()],
        }
    );
}

#[test]
fn parser_builds_session_import_command() {
    let command = parse_command_line("session.import --json /tmp/grm-export.json").unwrap();

    assert_eq!(
        command,
        SessionCommand::SessionImport {
            args: vec!["--json".into(), "/tmp/grm-export.json".into()],
        }
    );
}

#[test]
fn parser_builds_session_compact_command() {
    let command = parse_command_line("session.compact").unwrap();

    assert_eq!(command, SessionCommand::SessionCompact);
}

#[test]
fn parser_builds_transaction_commands() {
    assert_eq!(
        parse_command_line("tx.begin").unwrap(),
        SessionCommand::TxBegin
    );
    assert_eq!(
        parse_command_line("transaction.commit").unwrap(),
        SessionCommand::TxCommit
    );
}

#[test]
fn parser_preserves_traversal_terms_in_node_find() {
    let command = parse_command_line(
        r#"node.find User name="Alice Jones" via=out:Authored:Post end.title~"Hello" return=edge"#,
    )
    .unwrap();

    assert_eq!(
        command,
        SessionCommand::NodeFind {
            model_name: "User".into(),
            terms: vec![
                QueryTerm {
                    key: "name".into(),
                    value: "Alice Jones".into(),
                },
                QueryTerm {
                    key: "via".into(),
                    value: "out:Authored:Post".into(),
                },
                QueryTerm {
                    key: "end.title~".into(),
                    value: "Hello".into(),
                },
                QueryTerm {
                    key: "return".into(),
                    value: "edge".into(),
                },
            ],
        }
    );
}

#[test]
fn parser_reports_unterminated_quotes() {
    let err = parse_command_line(r#"node.find User name="Alice Jones"#).unwrap_err();
    assert!(err.to_string().contains("unterminated quoted string"));
    assert!(err.to_string().contains("line 1, column"));
    assert!(err.to_string().contains("^"));
}

#[test]
fn parser_reports_invalid_escape_sequences() {
    let err = parse_command_line("node.find User name=\"Alice\\qJones\"").unwrap_err();
    assert!(
        err.to_string()
            .contains("invalid escape sequence '\\q' in quoted string")
    );
    assert!(err.to_string().contains("line 1, column"));
    assert!(err.to_string().contains("^"));
}

#[test]
fn parser_reports_malformed_order_terms() {
    let err = parse_command_line("node.find User order=age").unwrap_err();
    assert!(
        err.to_string()
            .contains("order must use order=<field>:asc|desc[,<field>:asc|desc ...]")
    );
    assert!(err.to_string().contains("^"));

    let err = parse_command_line("node.find User order=age:up").unwrap_err();
    assert!(
        err.to_string()
            .contains("order direction must be asc or desc")
    );
    assert!(err.to_string().contains("^"));
}

#[test]
fn parser_reports_unknown_output_formats() {
    let err = parse_command_line("node.find User format=xml").unwrap_err();
    assert!(
        err.to_string()
            .contains("format must be one of: default, jsonl, table, graph")
    );
    assert!(err.to_string().contains("^"));
}

#[test]
fn parser_reports_invalid_query_term_shapes() {
    let err = parse_command_line("node.find User age>>40").unwrap_err();
    assert!(err.to_string().contains("invalid query term 'age>>40'"));
    assert!(err.to_string().contains("^"));
}

#[test]
fn parser_reports_multiline_error_locations() {
    let err = parse_command_line("node.find User \norder=age:up").unwrap_err();
    assert!(
        err.to_string()
            .contains("order direction must be asc or desc")
    );
    assert!(err.to_string().contains("line 2, column 1"));
    assert!(err.to_string().contains("order=age:up"));
    assert!(err.to_string().contains("^"));
}

fn find_terms(line: &str) -> Vec<(String, String)> {
    match parse_command_line(line).unwrap_or_else(|err| panic!("`{line}`: {err}")) {
        SessionCommand::NodeFind { terms, .. }
        | SessionCommand::EdgeFind { terms, .. }
        | SessionCommand::SessionExplainNodeFind { terms, .. }
        | SessionCommand::SessionProfileNodeFind { terms, .. }
        | SessionCommand::SessionExplainEdgeFind { terms, .. }
        | SessionCommand::SessionProfileEdgeFind { terms, .. } => terms
            .into_iter()
            .map(|term| (term.key, term.value))
            .collect(),
        other => panic!("`{line}` is not a find: {other:?}"),
    }
}

fn one_term(line: &str) -> (String, String) {
    let mut terms = find_terms(line);
    assert_eq!(terms.len(), 1, "`{line}`: {terms:?}");
    terms.remove(0)
}

fn term(key: &str, value: &str) -> (String, String) {
    (key.to_string(), value.to_string())
}

/// A quoted string may be empty: `name~""` filters on the empty string. Only
/// a term with nothing at all after its operator is refused.
#[test]
fn a_quoted_filter_value_may_be_empty() {
    for (line, expected) in [
        (r#"node.find Item name~"""#, term("name~", "")),
        (r#"node.find Item name="""#, term("name", "")),
        (r#"node.find Item name!="""#, term("name!", "")),
        (r#"node.find Item name>="""#, term("name>=", "")),
        (r#"node.find Item name<"""#, term("name<", "")),
        ("node.find Item name~''", term("name~", "")),
        (r#"edge.find Tagged note~"""#, term("note~", "")),
        (
            r#"session.explain node.find Item end.label~"""#,
            term("end.label~", ""),
        ),
    ] {
        assert_eq!(one_term(line), expected, "`{line}`");
    }
    assert_eq!(
        find_terms(r#"node.find Item name~"" via=out:TAGGED:Tag edge.note="" limit=1"#),
        [
            term("name~", ""),
            term("via", "out:TAGGED:Tag"),
            term("edge.note", ""),
            term("limit", "1"),
        ]
    );

    for line in [
        "node.find Item name~",
        "node.find Item name=",
        "node.find Item name>=",
        // The quotes have to be where the value is.
        r#"node.find Item ""name~"#,
    ] {
        let err = parse_command_line(line).unwrap_err().to_string();
        assert!(err.contains("invalid query term"), "`{line}`: {err}");
    }
}

/// A quoted character is never part of an operator, so a value that holds an
/// operator character is written in quotes.
#[test]
fn a_quoted_filter_value_may_hold_operator_characters() {
    for (line, expected) in [
        (r#"node.find Item name~">""#, term("name~", ">")),
        (r#"node.find Item name~"<""#, term("name~", "<")),
        (r#"node.find Item name~"~""#, term("name~", "~")),
        (r#"node.find Item name~"!=""#, term("name~", "!=")),
        (r#"node.find Item name~"=""#, term("name~", "=")),
        // label less than "=", not label `<=` nothing.
        (r#"node.find Item label<"=""#, term("label<", "=")),
        (r#"node.find Item label>"=""#, term("label>", "=")),
        (r#"node.find Item name="a>b""#, term("name", "a>b")),
        (r#"node.find Item name="a~b=c""#, term("name", "a~b=c")),
        (r#"node.find Item name!="x<=y""#, term("name!", "x<=y")),
        (r#"node.find Item name~">>""#, term("name~", ">>")),
        (r#"node.find Item name="<<""#, term("name", "<<")),
        ("node.find Item name~'>'", term("name~", ">")),
        // Only part of the value need be quoted.
        (r#"node.find Item name~a">"b"#, term("name~", "a>b")),
        (r#"node.find Item name~"a b>""#, term("name~", "a b>")),
        // Quotes and backslashes inside the quotes are escaped as before.
        (r#"node.find Item name~"\">\\""#, term("name~", "\">\\")),
        (r#"edge.find Tagged note~"<""#, term("note~", "<")),
        (
            r#"session.profile node.find Item edge.note~"!=""#,
            term("edge.note~", "!="),
        ),
        // A quoted key is still a key.
        (r#"node.find Item "name"~x"#, term("name~", "x")),
    ] {
        assert_eq!(one_term(line), expected, "`{line}`");
    }
}

/// Text that is not quoted is read exactly as it was: the operator is the
/// first of `!=`, `>=`, `<=`, `>`, `<`, `~`, `=` found anywhere in it, and
/// `>>` and `<<` are refused.
#[test]
fn unquoted_filter_terms_are_read_as_before() {
    for (line, expected) in [
        ("node.find Item age>=21", term("age>=", "21")),
        ("node.find Item age!=21", term("age!", "21")),
        ("node.find Item name~a=b", term("name~", "a=b")),
        ("node.find Item name=a~b", term("name=a~", "b")),
    ] {
        assert_eq!(one_term(line), expected, "`{line}`");
    }
    for line in [
        "node.find Item name~>",
        "node.find Item label<=",
        "node.find Item age>>40",
        "node.find Item age<<40",
        r#"node.find Item age>>"40""#,
    ] {
        let err = parse_command_line(line).unwrap_err().to_string();
        assert!(err.contains("invalid query term"), "`{line}`: {err}");
    }
    // Quoting does not change a value that needed none.
    assert_eq!(
        one_term(r#"node.find Item name="Alice Jones""#),
        term("name", "Alice Jones")
    );
    assert_eq!(
        one_term(r#"node.find Item order="age:desc""#),
        term("order", "age:desc")
    );
}
