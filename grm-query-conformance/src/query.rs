//! A `node.find` query in a neutral structured form.
//!
//! The same form is written to `expected/answers.json`, so a test on another
//! surface (Python, gRPC, MCP, Neo4j) can rebuild the query without this crate.

use serde::{Deserialize, Serialize};

use crate::value::Val;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
}

impl Op {
    pub const COMPARISONS: [Op; 6] = [Op::Eq, Op::Ne, Op::Gt, Op::Ge, Op::Lt, Op::Le];

    pub fn symbol(self) -> &'static str {
        match self {
            Op::Eq => "=",
            Op::Ne => "!=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Contains => "~",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub field: String,
    pub op: Op,
    pub value: Val,
}

impl Filter {
    pub fn new(field: &str, op: Op, value: Val) -> Self {
        Self {
            field: field.to_string(),
            op,
            value,
        }
    }

    fn display(&self, prefix: &str) -> String {
        format!(
            "{prefix}{}{}{}",
            self.field,
            self.op.symbol(),
            self.value.display()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    Out,
    In,
    Both,
}

impl Dir {
    pub fn keyword(self) -> &'static str {
        match self {
            Dir::Out => "out",
            Dir::In => "in",
            Dir::Both => "both",
        }
    }
}

/// One `via=` step. `link: None` is the wildcard `*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub dir: Dir,
    pub link: Option<String>,
    pub end: String,
}

impl Step {
    pub fn new(dir: Dir, link: &str, end: &str) -> Self {
        Self {
            dir,
            link: Some(link.to_string()),
            end: end.to_string(),
        }
    }
}

/// Which entity of each matching path is returned. A query with no `via`
/// steps always uses `Root`. `Edge` is the relationship of the final hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ret {
    Root,
    End,
    Edge,
}

impl Ret {
    pub const ALL: [Ret; 3] = [Ret::Root, Ret::End, Ret::Edge];

    pub fn keyword(self) -> &'static str {
        match self {
            Ret::Root => "root",
            Ret::End => "end",
            Ret::Edge => "edge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub field: String,
    pub desc: bool,
}

impl Order {
    pub fn asc(field: &str) -> Self {
        Self {
            field: field.to_string(),
            desc: false,
        }
    }

    pub fn desc(field: &str) -> Self {
        Self {
            field: field.to_string(),
            desc: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Query {
    pub root: String,
    pub root_filters: Vec<Filter>,
    pub via: Vec<Step>,
    pub end_filters: Vec<Filter>,
    pub edge_filters: Vec<Filter>,
    #[serde(rename = "return")]
    pub ret: Ret,
    pub order: Vec<Order>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

impl Query {
    pub fn flat(root: &str) -> Self {
        Self {
            root: root.to_string(),
            root_filters: Vec::new(),
            via: Vec::new(),
            end_filters: Vec::new(),
            edge_filters: Vec::new(),
            ret: Ret::Root,
            order: Vec::new(),
            limit: None,
            offset: None,
        }
    }

    pub fn traverse(root: &str, via: Vec<Step>, ret: Ret) -> Self {
        Self {
            via,
            ret,
            ..Self::flat(root)
        }
    }

    /// The same query with no `limit` and no `offset`.
    pub fn unpaged(&self) -> Self {
        Self {
            limit: None,
            offset: None,
            ..self.clone()
        }
    }

    /// The query written like a CLI `node.find` line. It is the case's
    /// description and its reproduction.
    pub fn describe(&self) -> String {
        let mut parts = vec![format!("node.find {}", self.root)];
        parts.extend(self.root_filters.iter().map(|filter| filter.display("")));
        for step in &self.via {
            parts.push(format!(
                "via={}:{}:{}",
                step.dir.keyword(),
                step.link.as_deref().unwrap_or("*"),
                step.end
            ));
        }
        parts.extend(self.end_filters.iter().map(|filter| filter.display("end.")));
        parts.extend(
            self.edge_filters
                .iter()
                .map(|filter| filter.display("edge.")),
        );
        if !self.via.is_empty() {
            parts.push(format!("return={}", self.ret.keyword()));
        }
        if !self.order.is_empty() {
            let terms = self
                .order
                .iter()
                .map(|order| {
                    let direction = if order.desc { "desc" } else { "asc" };
                    format!("{}:{direction}", order.field)
                })
                .collect::<Vec<_>>();
            parts.push(format!("order={}", terms.join(",")));
        }
        if let Some(limit) = self.limit {
            parts.push(format!("limit={limit}"));
        }
        if let Some(offset) = self.offset {
            parts.push(format!("offset={offset}"));
        }
        parts.join(" ")
    }
}
