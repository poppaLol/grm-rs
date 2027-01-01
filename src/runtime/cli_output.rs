//! What a CLI session prints for a command's result.
//!
//! The local session and the service-mode CLI both print through this module, so
//! the same result reads the same in either mode.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write as _};
use std::io::Write;
use std::time::Duration;

use serde_json::Value;

use super::catalog::{RuntimeNodeModel, RuntimeRelModel};
use super::parser::QueryTerm;
use super::select::{SelectCell, SelectColumnKind, SelectResponse};
use super::value::typed_value_payload;
use crate::{Result, StoredNode, StoredRel};

/// Terminal colors for CLI output; plain text when disabled.
#[derive(Debug, Clone, Copy)]
pub struct CliColors {
    enabled: bool,
}

impl CliColors {
    const GREEN: &'static str = "\x1b[32m";
    const BLUE: &'static str = "\x1b[34m";
    const ORANGE: &'static str = "\x1b[38;5;208m";
    const RESET: &'static str = "\x1b[0m";

    pub fn plain() -> Self {
        Self { enabled: false }
    }

    pub fn for_terminal(enabled: bool) -> Self {
        Self { enabled }
    }

    pub fn type_name(&self, text: &str) -> String {
        self.wrap(text, Self::GREEN)
    }

    pub fn property_name(&self, text: &str) -> String {
        self.wrap(text, Self::BLUE)
    }

    pub fn string_value(&self, text: &str) -> String {
        self.wrap(text, Self::ORANGE)
    }

    fn wrap(&self, text: &str, color: &str) -> String {
        if self.enabled {
            format!("{color}{text}{}", Self::RESET)
        } else {
            text.to_string()
        }
    }
}

/// How a table column's header is colored.
#[derive(Debug, Clone, Copy)]
pub enum TableHeaderKind {
    Plain,
    Property,
    Type,
}

/// The name, id field and declared fields of the model or link whose rows are
/// printed. The id is shown under the id field's own name, and table columns
/// follow the declared field order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowShape {
    pub name: String,
    pub id_field: String,
    pub fields: Vec<String>,
}

impl RowShape {
    /// The shape used when the schema could not be read: the id is shown as `id`
    /// and the columns are the property names the rows carry, in name order.
    pub fn undeclared<'a>(
        name: &str,
        props: impl IntoIterator<Item = &'a BTreeMap<String, Value>>,
    ) -> Self {
        let fields = props
            .into_iter()
            .flat_map(|props| props.keys().cloned())
            .collect::<BTreeSet<_>>();
        Self {
            name: name.to_string(),
            id_field: "id".to_string(),
            fields: fields.into_iter().collect(),
        }
    }
}

impl From<&RuntimeNodeModel> for RowShape {
    fn from(model: &RuntimeNodeModel) -> Self {
        Self {
            name: model.name.clone(),
            id_field: model.id_field_name.clone(),
            fields: model.fields.iter().map(|f| f.name.clone()).collect(),
        }
    }
}

impl From<&RuntimeRelModel> for RowShape {
    fn from(link: &RuntimeRelModel) -> Self {
        Self {
            name: link.name.clone(),
            id_field: link.id_field_name.clone(),
            fields: link.fields.iter().map(|f| f.name.clone()).collect(),
        }
    }
}

/// Writes what `model.list` prints: one table row per node model.
pub fn write_model_list<W: Write>(
    writer: &mut W,
    models: &[&RuntimeNodeModel],
    colors: &CliColors,
) -> Result<()> {
    writeln!(writer, "Models")?;
    if models.is_empty() {
        writeln!(writer, "  none")?;
        return Ok(());
    }
    let rows = models
        .iter()
        .map(|model| {
            vec![
                colors.type_name(&model.name),
                colors.property_name(&model.id_field_name),
                model.fields.len().to_string(),
            ]
        })
        .collect::<Vec<_>>();
    write_table(
        writer,
        &["model", "id field", "fields"],
        &[
            TableHeaderKind::Type,
            TableHeaderKind::Property,
            TableHeaderKind::Plain,
        ],
        &rows,
        colors,
    )
}

/// Writes what `link.list` prints: one table row per link.
pub fn write_link_list<W: Write>(
    writer: &mut W,
    links: &[&RuntimeRelModel],
    colors: &CliColors,
) -> Result<()> {
    writeln!(writer, "Links")?;
    if links.is_empty() {
        writeln!(writer, "  none")?;
        return Ok(());
    }
    let rows = links
        .iter()
        .map(|link| {
            vec![
                colors.type_name(&link.name),
                colors.property_name(&link.id_field_name),
                format!(
                    "{} -> {}",
                    colors.type_name(&link.from_model),
                    colors.type_name(&link.to_model)
                ),
                link.fields.len().to_string(),
            ]
        })
        .collect::<Vec<_>>();
    write_table(
        writer,
        &["link", "id field", "endpoints", "fields"],
        &[
            TableHeaderKind::Type,
            TableHeaderKind::Property,
            TableHeaderKind::Plain,
            TableHeaderKind::Plain,
        ],
        &rows,
        colors,
    )
}

/// Confirms a `model.define`.
pub fn write_node_model_defined<W: Write>(
    writer: &mut W,
    name: &str,
    colors: &CliColors,
) -> Result<()> {
    writeln!(writer, "Defined node model {}", colors.type_name(name))?;
    Ok(())
}

/// Confirms a `link.define`.
pub fn write_edge_model_defined<W: Write>(
    writer: &mut W,
    name: &str,
    colors: &CliColors,
) -> Result<()> {
    writeln!(writer, "Defined edge model {}", colors.type_name(name))?;
    Ok(())
}

/// Writes one node as a row: `Node S sid=1 {name=alpha}`. A created, updated or
/// found node prints as this.
pub fn write_node_row<W: Write>(
    writer: &mut W,
    model_name: &str,
    id_field: &str,
    node: &StoredNode,
    colors: &CliColors,
) -> Result<()> {
    writeln!(
        writer,
        "Node {} {}={} {}",
        colors.type_name(model_name),
        colors.property_name(id_field),
        node.id,
        format_props(&node.props, colors)
    )?;
    Ok(())
}

/// Writes one edge as a row: `Edge L lid=1 from=1 to=2 {note=4}`. A created,
/// updated or found edge prints as this.
pub fn write_edge_row<W: Write>(
    writer: &mut W,
    link_name: &str,
    id_field: &str,
    edge: &StoredRel,
    colors: &CliColors,
) -> Result<()> {
    writeln!(
        writer,
        "Edge {} {}={} from={} to={} {}",
        colors.type_name(link_name),
        colors.property_name(id_field),
        edge.id,
        edge.from,
        edge.to,
        format_props(&edge.props, colors)
    )?;
    Ok(())
}

/// Confirms a `node.delete`.
pub fn write_node_deleted<W: Write>(
    writer: &mut W,
    model_name: &str,
    id_field: &str,
    id: i64,
    colors: &CliColors,
) -> Result<()> {
    writeln!(
        writer,
        "Deleted node {} {}={id}",
        colors.type_name(model_name),
        colors.property_name(id_field)
    )?;
    Ok(())
}

/// Confirms an `edge.delete`.
pub fn write_edge_deleted<W: Write>(
    writer: &mut W,
    link_name: &str,
    id_field: &str,
    id: i64,
    colors: &CliColors,
) -> Result<()> {
    writeln!(
        writer,
        "Deleted edge {} {}={id}",
        colors.type_name(link_name),
        colors.property_name(id_field)
    )?;
    Ok(())
}

/// Writes found nodes in the default format: a count line, then one row each.
pub fn write_found_nodes<W: Write>(
    writer: &mut W,
    shape: &RowShape,
    nodes: &[StoredNode],
    colors: &CliColors,
) -> Result<()> {
    if nodes.is_empty() {
        writeln!(writer, "No nodes matched model '{}'.", shape.name)?;
        return Ok(());
    }
    writeln!(
        writer,
        "{} nodes matched model '{}'.",
        nodes.len(),
        shape.name
    )?;
    for node in nodes {
        write_node_row(writer, &shape.name, &shape.id_field, node, colors)?;
    }
    Ok(())
}

/// Writes found edges in the default format: a count line, then one row each.
pub fn write_found_edges<W: Write>(
    writer: &mut W,
    shape: &RowShape,
    edges: &[StoredRel],
    colors: &CliColors,
) -> Result<()> {
    if edges.is_empty() {
        writeln!(writer, "No edges matched link '{}'.", shape.name)?;
        return Ok(());
    }
    writeln!(
        writer,
        "{} edges matched link '{}'.",
        edges.len(),
        shape.name
    )?;
    for edge in edges {
        write_edge_row(writer, &shape.name, &shape.id_field, edge, colors)?;
    }
    Ok(())
}

/// Writes found nodes as a table: the id under the id field's name, then the
/// declared fields in order.
pub fn write_found_nodes_table<W: Write>(
    writer: &mut W,
    shape: &RowShape,
    nodes: &[StoredNode],
    colors: &CliColors,
) -> Result<()> {
    let mut headers = vec![shape.id_field.as_str()];
    headers.extend(shape.fields.iter().map(String::as_str));
    let header_kinds = vec![TableHeaderKind::Property; headers.len()];
    let rows = nodes
        .iter()
        .map(|node| {
            let mut row = vec![node.id.to_string()];
            row.extend(
                shape
                    .fields
                    .iter()
                    .map(|field| format_table_value(node.props.get(field), colors)),
            );
            row
        })
        .collect::<Vec<_>>();
    write_table(writer, &headers, &header_kinds, &rows, colors)
}

/// Writes found edges as a table: the id under the id field's name, the
/// endpoints and type, then the declared fields in order.
pub fn write_found_edges_table<W: Write>(
    writer: &mut W,
    shape: &RowShape,
    edges: &[StoredRel],
    colors: &CliColors,
) -> Result<()> {
    let mut headers = vec![shape.id_field.as_str(), "from", "to", "type"];
    headers.extend(shape.fields.iter().map(String::as_str));
    let mut header_kinds = vec![
        TableHeaderKind::Property,
        TableHeaderKind::Plain,
        TableHeaderKind::Plain,
        TableHeaderKind::Type,
    ];
    header_kinds.resize(headers.len(), TableHeaderKind::Property);
    let rows = edges
        .iter()
        .map(|edge| {
            let mut row = vec![
                edge.id.to_string(),
                edge.from.to_string(),
                edge.to.to_string(),
                colors.type_name(&edge.rel_type),
            ];
            row.extend(
                shape
                    .fields
                    .iter()
                    .map(|field| format_table_value(edge.props.get(field), colors)),
            );
            row
        })
        .collect::<Vec<_>>();
    write_table(writer, &headers, &header_kinds, &rows, colors)
}

/// How a `select` prints its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectOutputFormat {
    /// A table with one column per column of the result. The default.
    Table,
    /// One JSON object per row, from column name to cell.
    Jsonl,
}

impl SelectOutputFormat {
    /// The format a `select` command's `format=` term asks for. A select
    /// returns rows, not a graph, so `format=graph` is refused.
    pub fn from_terms(terms: &[QueryTerm]) -> Result<Self> {
        let raw = terms
            .iter()
            .rev()
            .find(|term| term.key == "format")
            .map(|term| term.value.as_str());
        match raw {
            None | Some("default" | "table") => Ok(Self::Table),
            Some("jsonl") => Ok(Self::Jsonl),
            _ => Err(crate::GrmError::Constraint(
                "select format must be one of: default, table, jsonl".into(),
            )),
        }
    }
}

/// One cell of a select as table text. A value prints as it does in a find's
/// table and a null cell is empty. A whole node prints as `Model(id) {props}`
/// and a whole edge as `Link(id) from->to {props}`.
fn format_select_cell(cell: &SelectCell, kind: &SelectColumnKind, colors: &CliColors) -> String {
    let model = match kind {
        SelectColumnKind::Node { model } | SelectColumnKind::Edge { model } => model.as_str(),
        SelectColumnKind::Value { .. } => "",
    };
    match cell {
        SelectCell::Node(node) => format!(
            "{}({}) {}",
            colors.type_name(model),
            node.id,
            format_props(&node.props, colors)
        ),
        SelectCell::Edge(edge) => format!(
            "{}({}) {}->{} {}",
            colors.type_name(model),
            edge.id,
            edge.from,
            edge.to,
            format_props(&edge.props, colors)
        ),
        SelectCell::Value(value) => format_value(value, colors),
        SelectCell::Null => String::new(),
    }
}

/// Writes the rows of a `select`. The local session and the service-mode CLI
/// both print a select through this.
pub fn write_select_rows<W: Write>(
    writer: &mut W,
    response: &SelectResponse,
    format: SelectOutputFormat,
    colors: &CliColors,
) -> Result<()> {
    match format {
        SelectOutputFormat::Jsonl => {
            for row in response.rows_as_json_objects() {
                writeln!(writer, "{row}")?;
            }
            Ok(())
        }
        SelectOutputFormat::Table => {
            let headers = response
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>();
            let header_kinds = vec![TableHeaderKind::Property; headers.len()];
            let rows = response
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .zip(&response.columns)
                        .map(|(cell, column)| format_select_cell(cell, &column.kind, colors))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            write_table(writer, &headers, &header_kinds, &rows, colors)?;
            let count = response.rows.len();
            writeln!(
                writer,
                "{count} {}",
                if count == 1 { "row" } else { "rows" }
            )?;
            Ok(())
        }
    }
}

/// Writes the heading of `session.explain <command> <target>`.
pub fn write_explain_heading<W: Write>(writer: &mut W, command: &str, target: &str) -> Result<()> {
    writeln!(writer, "Current logical plan for {command} {target}")?;
    Ok(())
}

/// Writes the heading of `session.profile <command> <target>`.
pub fn write_profile_heading<W: Write>(writer: &mut W, command: &str, target: &str) -> Result<()> {
    writeln!(writer, "Profile for {command} {target}")?;
    Ok(())
}

/// Writes a plan's steps, numbered from 1.
pub fn write_plan_steps<W: Write, S: Display>(
    writer: &mut W,
    steps: impl IntoIterator<Item = S>,
) -> Result<()> {
    writeln!(writer, "Plan steps:")?;
    for (index, step) in steps.into_iter().enumerate() {
        writeln!(writer, "  {}. {}", index + 1, step)?;
    }
    Ok(())
}

/// Writes the row count and elapsed time that end a profile.
pub fn write_profile_totals<W: Write>(
    writer: &mut W,
    row_count: u64,
    elapsed: Duration,
) -> Result<()> {
    writeln!(writer, "Result rows: {row_count}")?;
    writeln!(writer, "Elapsed: {}", format_profile_duration(elapsed))?;
    Ok(())
}

pub(crate) fn format_profile_duration(duration: Duration) -> String {
    if duration.as_secs() > 0 {
        format!("{:.3}s", duration.as_secs_f64())
    } else if duration.as_millis() > 0 {
        format!("{:.3}ms", duration.as_secs_f64() * 1_000.0)
    } else {
        format!("{}us", duration.as_micros())
    }
}

fn format_props(props: &BTreeMap<String, Value>, colors: &CliColors) -> String {
    if props.is_empty() {
        return "{}".into();
    }

    let mut parts = Vec::new();
    for (key, value) in props {
        parts.push(format!(
            "{}={}",
            colors.property_name(key),
            format_value(value, colors)
        ));
    }
    format!("{{{}}}", parts.join(" "))
}

pub(crate) fn format_value(value: &Value, colors: &CliColors) -> String {
    if let Some(text) = typed_value_payload(value) {
        return text.to_string();
    }
    match value {
        Value::String(s) => {
            if s.contains(char::is_whitespace) {
                colors.string_value(&format!("\"{s}\""))
            } else {
                colors.string_value(s)
            }
        }
        _ => value.to_string(),
    }
}

fn format_table_value(value: Option<&Value>, colors: &CliColors) -> String {
    match value {
        Some(value) => format_value(value, colors),
        None => String::new(),
    }
}

/// Writes a bordered table. Cell widths ignore color codes.
pub fn write_table<W: Write, H: AsRef<str>>(
    writer: &mut W,
    headers: &[H],
    header_kinds: &[TableHeaderKind],
    rows: &[Vec<String>],
    colors: &CliColors,
) -> Result<()> {
    let mut widths: Vec<usize> = headers.iter().map(|header| header.as_ref().len()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(visible_width(cell));
        }
    }

    let styled = headers
        .iter()
        .zip(header_kinds.iter())
        .map(|(header, kind)| match kind {
            TableHeaderKind::Plain => header.as_ref().to_string(),
            TableHeaderKind::Property => colors.property_name(header.as_ref()),
            TableHeaderKind::Type => colors.type_name(header.as_ref()),
        })
        .collect::<Vec<_>>();

    let border = format_table_border(&widths);
    writeln!(writer, "{border}")?;
    writeln!(writer, "{}", format_table_row(&styled, &widths))?;
    writeln!(writer, "{border}")?;
    for row in rows {
        writeln!(writer, "{}", format_table_row(row, &widths))?;
    }
    writeln!(writer, "{border}")?;
    Ok(())
}

fn format_table_border(widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('+');
    for width in widths {
        let _ = write!(line, "{}+", "-".repeat(*width + 2));
    }
    line
}

fn format_table_row(cells: &[String], widths: &[usize]) -> String {
    let mut line = String::new();
    line.push('|');
    for (cell, width) in cells.iter().zip(widths.iter()) {
        let padding = width.saturating_sub(visible_width(cell));
        let _ = write!(line, " {}{} |", cell, " ".repeat(padding));
    }
    line
}

fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut width = 0;

    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += 1;
            if index < bytes.len() && bytes[index] == b'[' {
                index += 1;
                while index < bytes.len() && bytes[index] != b'm' {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
                continue;
            }
        }

        if let Some(ch) = text[index..].chars().next() {
            width += 1;
            index += ch.len_utf8();
        } else {
            break;
        }
    }

    width
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_width_ignores_ansi_colors() {
        let colors = CliColors::for_terminal(true);
        assert_eq!(visible_width(&colors.type_name("User")), 4);
        assert_eq!(visible_width(&colors.property_name("name")), 4);
    }

    #[test]
    fn profile_durations_use_the_largest_fitting_unit() {
        assert_eq!(format_profile_duration(Duration::from_micros(42)), "42us");
        assert_eq!(
            format_profile_duration(Duration::from_micros(1_500)),
            "1.500ms"
        );
        assert_eq!(
            format_profile_duration(Duration::from_micros(2_250_000)),
            "2.250s"
        );
    }
}
