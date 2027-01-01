use crate::{GrmError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedToken {
    text: String,
    start: usize,
    /// The parts of `text` that were written inside quotes, as byte ranges.
    /// An empty pair of quotes leaves an empty range where it stood.
    quoted: Vec<std::ops::Range<usize>>,
}

impl ParsedToken {
    /// The first place `pattern` stands in the text with none of it written
    /// inside quotes.
    fn find_unquoted(&self, pattern: &str) -> Option<usize> {
        self.text
            .match_indices(pattern)
            .map(|(at, _)| at)
            .find(|at| {
                let end = at + pattern.len();
                !self
                    .quoted
                    .iter()
                    .any(|quoted| quoted.start < end && *at < quoted.end)
            })
    }

    /// Whether the text ends with a quoted part, which may be empty: `""`.
    fn ends_quoted(&self) -> bool {
        self.quoted
            .iter()
            .any(|quoted| quoted.end == self.text.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValueArg {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerm {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCommand {
    Help,
    Exit,
    SessionDescribe {
        verbose: bool,
    },
    SessionIndexes {
        verbose: bool,
    },
    TxBegin,
    TxCommit,
    ModelDefine {
        args: Vec<String>,
    },
    ModelList,
    ModelShow {
        name: String,
    },
    LinkDefine {
        args: Vec<String>,
    },
    LinkList,
    LinkShow {
        name: String,
    },
    NodeCreate {
        binding: Option<String>,
        model_name: String,
        assignments: Vec<KeyValueArg>,
    },
    NodeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
    },
    SessionExplainNodeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
        verbose: bool,
    },
    SessionProfileNodeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
        verbose: bool,
    },
    NodeUpdate {
        model_name: String,
        id: String,
        assignments: Vec<KeyValueArg>,
    },
    NodeDelete {
        model_name: String,
        id: String,
    },
    EdgeCreate {
        model_name: String,
        assignments: Vec<KeyValueArg>,
    },
    EdgeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
    },
    /// `select <Root>|<alias>=<Root> [terms ...]`: a traversal that returns
    /// rows of columns. `root` is the first argument as written; the terms
    /// become a typed request in
    /// [`SelectRequest::from_command_terms`](crate::SelectRequest::from_command_terms).
    Select {
        root: String,
        terms: Vec<QueryTerm>,
    },
    SessionExplainEdgeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
        verbose: bool,
    },
    SessionProfileEdgeFind {
        model_name: String,
        terms: Vec<QueryTerm>,
        verbose: bool,
    },
    EdgeUpdate {
        model_name: String,
        id: String,
        assignments: Vec<KeyValueArg>,
    },
    EdgeDelete {
        model_name: String,
        id: String,
    },
    SessionSave {
        args: Vec<String>,
    },
    SessionLoad {
        args: Vec<String>,
    },
    SessionImport {
        args: Vec<String>,
    },
    SessionExport {
        args: Vec<String>,
    },
    SessionCompact,
    SessionAutocommit {
        args: Vec<String>,
    },
    Unknown {
        raw: String,
    },
}

pub fn parse_command_line(input: &str) -> Result<SessionCommand> {
    let trimmed = input.trim();
    let tokens = tokenize_command_line_internal(trimmed)?;
    if tokens.is_empty() {
        return Ok(SessionCommand::Unknown { raw: String::new() });
    }

    let command = tokens[0].text.as_str();
    let args = &tokens[1..];

    match command {
        "?" | "help" | "session.help" => Ok(SessionCommand::Help),
        "exit" | "session.exit" => Ok(SessionCommand::Exit),
        "session.describe" => Ok(SessionCommand::SessionDescribe {
            verbose: parse_optional_verbose_flag(command, args)?,
        }),
        "session.indexes" => Ok(SessionCommand::SessionIndexes {
            verbose: parse_optional_verbose_flag(command, args)?,
        }),
        "tx.begin" | "transaction.begin" => {
            if !args.is_empty() {
                return Err(GrmError::Constraint("usage: tx.begin".to_string()));
            }
            Ok(SessionCommand::TxBegin)
        }
        "tx.commit" | "transaction.commit" => {
            if !args.is_empty() {
                return Err(GrmError::Constraint("usage: tx.commit".to_string()));
            }
            Ok(SessionCommand::TxCommit)
        }
        "model.define" => Ok(SessionCommand::ModelDefine {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "model.list" => Ok(SessionCommand::ModelList),
        "model.show" => Ok(SessionCommand::ModelShow {
            name: expect_single_arg(command, args)?.to_string(),
        }),
        "link.define" => Ok(SessionCommand::LinkDefine {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "link.list" => Ok(SessionCommand::LinkList),
        "link.show" => Ok(SessionCommand::LinkShow {
            name: expect_single_arg(command, args)?.to_string(),
        }),
        "let" => parse_let_command(args, trimmed),
        "node.create" => parse_node_create(command, args, trimmed, None),
        "node.find" => Ok(SessionCommand::NodeFind {
            model_name: required_positional(command, args, 0)?.to_string(),
            terms: parse_query_terms(&args[1..], trimmed)?,
        }),
        "node.update" | "node.edit" => Ok(SessionCommand::NodeUpdate {
            model_name: required_positional(command, args, 0)?.to_string(),
            id: required_positional(command, args, 1)?.to_string(),
            assignments: parse_assignments(&args[2..], trimmed)?,
        }),
        "node.delete" => Ok(SessionCommand::NodeDelete {
            model_name: required_positional(command, args, 0)?.to_string(),
            id: required_positional(command, args, 1)?.to_string(),
        }),
        "edge.create" => Ok(SessionCommand::EdgeCreate {
            model_name: required_positional(command, args, 0)?.to_string(),
            assignments: parse_assignments(&args[1..], trimmed)?,
        }),
        "edge.find" => Ok(SessionCommand::EdgeFind {
            model_name: required_positional(command, args, 0)?.to_string(),
            terms: parse_query_terms(&args[1..], trimmed)?,
        }),
        "select" => Ok(SessionCommand::Select {
            root: required_positional(command, args, 0)?.to_string(),
            terms: parse_query_terms(&args[1..], trimmed)?,
        }),
        "session.explain" => parse_session_introspection(command, args, trimmed, false),
        "session.profile" => parse_session_introspection(command, args, trimmed, true),
        "edge.update" | "edge.edit" => Ok(SessionCommand::EdgeUpdate {
            model_name: required_positional(command, args, 0)?.to_string(),
            id: required_positional(command, args, 1)?.to_string(),
            assignments: parse_assignments(&args[2..], trimmed)?,
        }),
        "edge.delete" => Ok(SessionCommand::EdgeDelete {
            model_name: required_positional(command, args, 0)?.to_string(),
            id: required_positional(command, args, 1)?.to_string(),
        }),
        "session.save" => Ok(SessionCommand::SessionSave {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "session.load" => Ok(SessionCommand::SessionLoad {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "session.import" => Ok(SessionCommand::SessionImport {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "session.export" => Ok(SessionCommand::SessionExport {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        "session.compact" => {
            if !args.is_empty() {
                return Err(GrmError::Constraint("usage: session.compact".to_string()));
            }
            Ok(SessionCommand::SessionCompact)
        }
        "session.autocommit" => Ok(SessionCommand::SessionAutocommit {
            args: args.iter().map(|token| token.text.clone()).collect(),
        }),
        _ => Ok(SessionCommand::Unknown {
            raw: trimmed.to_string(),
        }),
    }
}

fn parse_session_introspection(
    command: &str,
    args: &[ParsedToken],
    input: &str,
    profile: bool,
) -> Result<SessionCommand> {
    let (verbose, args) = strip_optional_verbose_flag(args);
    let nested = required_positional(command, args, 0)?;
    match nested {
        "node.find" => {
            let model_name = required_positional(command, args, 1)?.to_string();
            let terms = parse_query_terms(&args[2..], input)?;
            if profile {
                Ok(SessionCommand::SessionProfileNodeFind {
                    model_name,
                    terms,
                    verbose,
                })
            } else {
                Ok(SessionCommand::SessionExplainNodeFind {
                    model_name,
                    terms,
                    verbose,
                })
            }
        }
        "edge.find" => {
            let model_name = required_positional(command, args, 1)?.to_string();
            let terms = parse_query_terms(&args[2..], input)?;
            if profile {
                Ok(SessionCommand::SessionProfileEdgeFind {
                    model_name,
                    terms,
                    verbose,
                })
            } else {
                Ok(SessionCommand::SessionExplainEdgeFind {
                    model_name,
                    terms,
                    verbose,
                })
            }
        }
        _ => Err(constraint_at(
            input,
            args.first().map(|token| token.start).unwrap_or(input.len()),
            format!(
                "usage: {command} node.find <ModelName> [terms...] | {command} edge.find <LinkName> [terms...]"
            ),
        )),
    }
}

fn parse_optional_verbose_flag(command: &str, args: &[ParsedToken]) -> Result<bool> {
    match args {
        [] => Ok(false),
        [arg] if arg.text == "--verbose" => Ok(true),
        _ => Err(GrmError::Constraint(format!(
            "usage: {command} [--verbose]"
        ))),
    }
}

fn strip_optional_verbose_flag(args: &[ParsedToken]) -> (bool, &[ParsedToken]) {
    if args.first().map(|arg| arg.text.as_str()) == Some("--verbose") {
        (true, &args[1..])
    } else {
        (false, args)
    }
}

fn parse_let_command(args: &[ParsedToken], input: &str) -> Result<SessionCommand> {
    let binding = required_positional("let", args, 0)?;
    validate_binding_name(binding, input, args[0].start)?;

    let equals = required_positional("let", args, 1)?;
    if equals != "=" {
        return Err(constraint_at(
            input,
            args.get(1).map(|token| token.start).unwrap_or(input.len()),
            "usage: let <name> = node.create <ModelName> [field=value ...]",
        ));
    }

    let nested_command = required_positional("let", args, 2)?;
    match nested_command {
        "node.create" => {
            parse_node_create(nested_command, &args[3..], input, Some(binding.to_string()))
        }
        _ => Err(constraint_at(
            input,
            args.get(2).map(|token| token.start).unwrap_or(input.len()),
            "let currently supports node.create only",
        )),
    }
}

fn parse_node_create(
    command: &str,
    args: &[ParsedToken],
    input: &str,
    binding: Option<String>,
) -> Result<SessionCommand> {
    Ok(SessionCommand::NodeCreate {
        binding,
        model_name: required_positional(command, args, 0)?.to_string(),
        assignments: parse_assignments(&args[1..], input)?,
    })
}

fn validate_binding_name(name: &str, input: &str, start: usize) -> Result<()> {
    if name.is_empty() {
        return Err(constraint_at(input, start, "binding name cannot be empty"));
    }

    let mut chars = name.chars();
    let first = chars
        .next()
        .ok_or_else(|| constraint_at(input, start, "binding name cannot be empty"))?;

    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(constraint_at(
            input,
            start,
            "binding name must start with a letter or underscore",
        ));
    }

    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err(constraint_at(
            input,
            start,
            "binding name must contain only ASCII letters, digits, or underscores",
        ));
    }

    Ok(())
}

fn tokenize_command_line_internal(input: &str) -> Result<Vec<ParsedToken>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut current_start = 0usize;
    let mut current_quoted = Vec::new();
    let mut quoted_from = 0usize;
    let mut chars = input.char_indices().peekable();
    let mut quote: Option<char> = None;
    let mut quote_start: Option<usize> = None;

    while let Some((index, ch)) = chars.next() {
        match quote {
            Some(q) => match ch {
                '\\' => {
                    let Some((_, next)) = chars.next() else {
                        return Err(constraint_at(
                            input,
                            index,
                            "unterminated escape sequence in quoted string",
                        ));
                    };
                    current.push(match next {
                        'n' => '\n',
                        't' => '\t',
                        '\\' => '\\',
                        '\'' => '\'',
                        '"' => '"',
                        other => {
                            return Err(constraint_at(
                                input,
                                index,
                                format!("invalid escape sequence '\\{other}' in quoted string"),
                            ));
                        }
                    });
                }
                _ if ch == q => {
                    quote = None;
                    quote_start = None;
                    current_quoted.push(quoted_from..current.len());
                }
                _ => current.push(ch),
            },
            None => match ch {
                '"' | '\'' => {
                    if current.is_empty() {
                        current_start = index;
                    }
                    quote = Some(ch);
                    quote_start = Some(index);
                    quoted_from = current.len();
                }
                c if c.is_whitespace() => {
                    let quoted = std::mem::take(&mut current_quoted);
                    if !current.is_empty() {
                        tokens.push(ParsedToken {
                            text: std::mem::take(&mut current),
                            start: current_start,
                            quoted,
                        });
                    }
                }
                _ => {
                    if current.is_empty() {
                        current_start = index;
                    }
                    current.push(ch)
                }
            },
        }
    }

    if quote.is_some() {
        return Err(constraint_at(
            input,
            quote_start.unwrap_or(input.len().saturating_sub(1)),
            "unterminated quoted string",
        ));
    }

    if !current.is_empty() {
        tokens.push(ParsedToken {
            text: current,
            start: current_start,
            quoted: current_quoted,
        });
    }

    Ok(tokens)
}

pub fn parse_query_terms_from_strs(args: &[&str]) -> Result<Vec<QueryTerm>> {
    let mut terms = Vec::new();
    for arg in args {
        // Each argument is one term as plain text: nothing in it is quoted.
        let token = ParsedToken {
            text: (*arg).to_string(),
            start: 0,
            quoted: Vec::new(),
        };
        let (key, value) = split_query_term(&token, arg)?;
        terms.push(QueryTerm {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(terms)
}

fn parse_assignments(args: &[ParsedToken], input: &str) -> Result<Vec<KeyValueArg>> {
    let mut assignments = Vec::new();
    for arg in args {
        let Some((key, value)) = arg.text.split_once('=') else {
            return Err(constraint_at(
                input,
                arg.start,
                format!("expected key=value argument, got '{}'", arg.text),
            ));
        };
        assignments.push(KeyValueArg {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(assignments)
}

fn parse_query_terms(args: &[ParsedToken], input: &str) -> Result<Vec<QueryTerm>> {
    let mut terms = Vec::new();
    for arg in args {
        let (key, value) = split_query_term(arg, input)?;
        terms.push(QueryTerm {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(terms)
}

/// Splits one filter or control term into its key and its value.
///
/// The operator is the first of `!=`, `>=`, `<=`, `>`, `<`, `~`, `=` that
/// stands anywhere in the term outside quotes. The key is the text before it,
/// with the operator kept on the end unless it is `=` (`!=` is kept as `!`),
/// and the value is everything after it.
///
/// Quotes mark text that is a value and nothing else:
///
/// - A quoted character is never part of an operator. `name~">"` is `name`
///   contains `>`, and `label<"="` is `label` less than `=`.
/// - A quoted string may be empty. `name~""` compares with the empty string.
///   A term with nothing at all after its operator (`name~`) is refused.
///
/// `>>` and `<<` outside quotes are refused. A term with no quotes in it is
/// read exactly as it was before quotes were given this meaning.
fn split_query_term<'a>(token: &'a ParsedToken, input: &str) -> Result<(&'a str, &'a str)> {
    let arg = token.text.as_str();
    let invalid = || constraint_at(input, token.start, format!("invalid query term '{arg}'"));
    if token.find_unquoted(">>").is_some() || token.find_unquoted("<<").is_some() {
        return Err(invalid());
    }

    for operator in ["!=", ">=", "<=", ">", "<", "~", "="] {
        let Some(at) = token.find_unquoted(operator) else {
            continue;
        };
        let value = &arg[at + operator.len()..];
        if at == 0 || (value.is_empty() && !token.ends_quoted()) {
            return Err(invalid());
        }
        let key = match operator {
            "=" => &arg[..at],
            "!=" => &arg[..at + 1],
            _ => &arg[..at + operator.len()],
        };
        if key == "order" {
            validate_order_term_shape(value, input, token.start)?;
        }
        if key == "format" {
            validate_format_term_shape(value, input, token.start)?;
        }
        return Ok((key, value));
    }

    Err(invalid())
}

fn validate_format_term_shape(raw: &str, input: &str, start: usize) -> Result<()> {
    match raw {
        "default" | "jsonl" | "table" | "graph" => Ok(()),
        _ => Err(constraint_at(
            input,
            start,
            "format must be one of: default, jsonl, table, graph",
        )),
    }
}

fn validate_order_term_shape(raw: &str, input: &str, start: usize) -> Result<()> {
    for segment in raw.split(',') {
        let Some((field, direction)) = segment.split_once(':') else {
            return Err(constraint_at(
                input,
                start,
                "order must use order=<field>:asc|desc[,<field>:asc|desc ...]",
            ));
        };

        if field.is_empty() {
            return Err(constraint_at(
                input,
                start,
                "order must use order=<field>:asc|desc[,<field>:asc|desc ...]",
            ));
        }

        match direction {
            "asc" | "desc" => {}
            _ => {
                return Err(constraint_at(
                    input,
                    start,
                    "order direction must be asc or desc",
                ));
            }
        }
    }

    Ok(())
}

fn expect_single_arg<'a>(command: &str, args: &'a [ParsedToken]) -> Result<&'a str> {
    if args.len() != 1 {
        return Err(GrmError::Constraint(format!("usage: {command} <name>")));
    }
    Ok(args[0].text.as_str())
}

fn required_positional<'a>(
    command: &str,
    args: &'a [ParsedToken],
    index: usize,
) -> Result<&'a str> {
    args.get(index)
        .map(|token| token.text.as_str())
        .ok_or_else(|| GrmError::Constraint(format!("missing required argument for {command}")))
}

fn constraint_at(input: &str, offset: usize, message: impl Into<String>) -> GrmError {
    let offset = offset.min(input.len());
    let line_start = input[..offset].rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let line_end = input[offset..]
        .find('\n')
        .map(|idx| offset + idx)
        .unwrap_or(input.len());
    let line = &input[line_start..line_end];
    let line_number = input[..offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    let column = input[line_start..offset].chars().count() + 1;
    let caret_pad = " ".repeat(column.saturating_sub(1));

    GrmError::Constraint(format!(
        "{} at line {}, column {}\n{}\n{}^",
        message.into(),
        line_number,
        column,
        line,
        caret_pad
    ))
}
