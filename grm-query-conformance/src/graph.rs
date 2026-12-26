//! The fixed reference graph.
//!
//! 25 nodes and 42 edges with deliberately awkward shapes. Every node and
//! edge has a unique `key`, so answers can be compared across backends whose
//! internal ids differ. Changing anything here changes expected answers:
//! regenerate `expected/answers.json` (see the README) and review the diff.
//!
//! Shapes in the `LINKS` (Item to Item) edges:
//!
//! - fan-out: `i01` to `i02`, `i03`, `i04`
//! - fan-in: `i02`, `i03`, `i04` to `i05` (shared intermediates, shared end)
//! - parallel edges: `l07` and `l08`, both `i02` to `i03`
//! - 2-cycle: `i05` and `i06`
//! - 3-cycle: `i07`, `i08`, `i09`
//! - self-loop: `l15` on `i10`
//!
//! `i12` has no edges at all and almost no fields. `o6` owns nothing. `t7` is
//! tagged by nothing. `Ghost` and `GHOSTED` have no instances. `RELATED` (Tag
//! to Tag) has its own 2-cycle and self-loop.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::value::{Kind, Val};

#[derive(Debug, Clone, Serialize)]
pub struct Field {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeModel {
    pub name: &'static str,
    pub id_field: &'static str,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EdgeModel {
    pub name: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    pub id_field: &'static str,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Node {
    pub model: &'static str,
    pub key: &'static str,
    /// Every present field, including `key`.
    pub props: BTreeMap<&'static str, Val>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Edge {
    pub model: &'static str,
    pub key: &'static str,
    pub from: &'static str,
    pub to: &'static str,
    /// Every present field, including `key`.
    pub props: BTreeMap<&'static str, Val>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Graph {
    pub node_models: Vec<NodeModel>,
    pub edge_models: Vec<EdgeModel>,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn node_model(&self, name: &str) -> Option<&NodeModel> {
        self.node_models.iter().find(|model| model.name == name)
    }

    pub fn edge_model(&self, name: &str) -> Option<&EdgeModel> {
        self.edge_models.iter().find(|model| model.name == name)
    }

    pub fn node_index(&self, key: &str) -> usize {
        self.nodes
            .iter()
            .position(|node| node.key == key)
            .unwrap_or_else(|| panic!("no node with key {key}"))
    }
}

pub const KEY: &str = "key";

fn fields(optional: &[(&'static str, Kind)]) -> Vec<Field> {
    let mut all = vec![Field {
        name: KEY,
        kind: Kind::String,
        required: true,
    }];
    all.extend(optional.iter().map(|(name, kind)| Field {
        name,
        kind: *kind,
        required: false,
    }));
    all
}

fn s(text: &str) -> Option<Val> {
    Some(Val::String(text.to_string()))
}
fn i(int: i64) -> Option<Val> {
    Some(Val::Int(int))
}
fn f(float: f64) -> Option<Val> {
    Some(Val::Float(float))
}
fn b(flag: bool) -> Option<Val> {
    Some(Val::Bool(flag))
}
fn raw(base64: &str) -> Option<Val> {
    Some(Val::Bytes(base64.to_string()))
}
fn dec(text: &str) -> Option<Val> {
    Some(Val::Decimal(text.to_string()))
}
fn date(text: &str) -> Option<Val> {
    Some(Val::Date(text.to_string()))
}
fn at(text: &str) -> Option<Val> {
    Some(Val::DateTime(text.to_string()))
}
fn dur(text: &str) -> Option<Val> {
    Some(Val::Duration(text.to_string()))
}
fn uid(digit: char) -> Option<Val> {
    let d = digit.to_string();
    Some(Val::Uuid(format!(
        "{}-{}-{}-{}-{}",
        d.repeat(8),
        d.repeat(4),
        d.repeat(4),
        d.repeat(4),
        d.repeat(12)
    )))
}

fn props(
    key: &'static str,
    names: &[&'static str],
    values: Vec<Option<Val>>,
) -> BTreeMap<&'static str, Val> {
    assert_eq!(names.len(), values.len(), "row {key} has the wrong width");
    let mut map = BTreeMap::new();
    map.insert(KEY, Val::String(key.to_string()));
    for (name, value) in names.iter().zip(values) {
        if let Some(value) = value {
            map.insert(*name, value);
        }
    }
    map
}

const ITEM: [&str; 12] = [
    "name", "n", "f", "ok", "raw", "amt", "day", "at", "dur", "uid", "grp", "rank",
];
const TAG: [&str; 4] = ["label", "weight", "score", "on"];
const OWNER: [&str; 4] = ["name", "level", "active", "joined"];
const LINKS: [&str; 5] = ["w", "kind", "score", "since", "ok"];
const TAGGED: [&str; 3] = ["w", "note", "amt"];
const OWNS: [&str; 3] = ["share", "primary", "dur"];
const RELATED: [&str; 1] = ["w"];

/// Build the reference graph. The result is the same on every call.
pub fn reference_graph() -> Graph {
    let node_models = vec![
        NodeModel {
            name: "Item",
            id_field: "itemId",
            fields: fields(&[
                ("name", Kind::String),
                ("n", Kind::Int),
                ("f", Kind::Float),
                ("ok", Kind::Bool),
                ("raw", Kind::Bytes),
                ("amt", Kind::Decimal),
                ("day", Kind::Date),
                ("at", Kind::DateTime),
                ("dur", Kind::Duration),
                ("uid", Kind::Uuid),
                ("grp", Kind::String),
                ("rank", Kind::Int),
            ]),
        },
        NodeModel {
            name: "Tag",
            id_field: "tagId",
            fields: fields(&[
                ("label", Kind::String),
                ("weight", Kind::Int),
                ("score", Kind::Float),
                ("on", Kind::Date),
            ]),
        },
        NodeModel {
            name: "Owner",
            id_field: "ownerId",
            fields: fields(&[
                ("name", Kind::String),
                ("level", Kind::Int),
                ("active", Kind::Bool),
                ("joined", Kind::DateTime),
            ]),
        },
        NodeModel {
            name: "Ghost",
            id_field: "ghostId",
            fields: fields(&[("name", Kind::String)]),
        },
    ];
    let edge_models = vec![
        EdgeModel {
            name: "LINKS",
            from: "Item",
            to: "Item",
            id_field: "linksId",
            fields: fields(&[
                ("w", Kind::Int),
                ("kind", Kind::String),
                ("score", Kind::Float),
                ("since", Kind::Date),
                ("ok", Kind::Bool),
            ]),
        },
        EdgeModel {
            name: "TAGGED",
            from: "Item",
            to: "Tag",
            id_field: "taggedId",
            fields: fields(&[
                ("w", Kind::Int),
                ("note", Kind::String),
                ("amt", Kind::Decimal),
            ]),
        },
        EdgeModel {
            name: "OWNS",
            from: "Owner",
            to: "Item",
            id_field: "ownsId",
            fields: fields(&[
                ("share", Kind::Decimal),
                ("primary", Kind::Bool),
                ("dur", Kind::Duration),
            ]),
        },
        EdgeModel {
            name: "RELATED",
            from: "Tag",
            to: "Tag",
            id_field: "relatedId",
            fields: fields(&[("w", Kind::Int)]),
        },
        EdgeModel {
            name: "GHOSTED",
            from: "Item",
            to: "Ghost",
            id_field: "ghostedId",
            fields: fields(&[("w", Kind::Int)]),
        },
    ];

    let item = |key, values| Node {
        model: "Item",
        key,
        props: props(key, &ITEM, values),
    };
    let tag = |key, values| Node {
        model: "Tag",
        key,
        props: props(key, &TAG, values),
    };
    let owner = |key, values| Node {
        model: "Owner",
        key,
        props: props(key, &OWNER, values),
    };
    #[rustfmt::skip]
    let nodes = vec![
        //          name              n                       f            ok        raw           amt           day                  at                                    dur                     uid       grp     rank
        item("i01", vec![s("alpha"),      i(1),                   f(1.5),      b(true),  raw("AQ=="),  dec("1.5"),   date("2026-01-10"),  at("2026-01-10T08:00:00Z"),           dur("PT30S"),           uid('1'), s("a"), i(1)]),
        item("i02", vec![s("a>b"),        i(5),                   f(2.5),      b(false), raw("Ag=="),  dec("2.25"),  date("2026-06-15"),  at("2026-06-15T10:00:00Z"),           dur("PT60S"),           uid('2'), s("a"), i(2)]),
        item("i03", vec![s("a<b"),        i(9),                   f(10.5),     b(true),  raw("Aw=="),  dec("10"),    date("2026-12-25"),  at("2026-12-25T23:59:59Z"),           dur("PT600S"),          uid('3'), s("b"), i(2)]),
        item("i04", vec![s("x~y"),        i(-3),                  f(-0.0),     None,     raw("+w=="),  dec("-2.5"),  date("2024-02-29"),  at("2024-02-29T00:00:00.5Z"),         dur("-PT1.5S"),         None,     s("b"), None]),
        item("i05", vec![s("p!=q"),       i(0),                   f(0.0),      b(false), raw(""),      dec("0"),     date("1999-12-31"),  at("1999-12-31T23:59:59.999999999Z"), dur("PT0S"),            uid('0'), None,   i(1)]),
        item("i06", vec![s("k=v"),        None,                   None,        None,     None,         None,         None,                None,                                 None,                   None,     s("a"), i(3)]),
        item("i07", vec![s("two words"),  i(9_007_199_254_740_993), f(1e300),  b(true),  raw("AP8="),  dec("100000000000000000000.000000000000000001"), None, at("2026-06-15T10:00:00.000000001Z"), dur("PT0.000000001S"), uid('f'), s("c"), None]),
        item("i08", vec![s("say \"hi\""), i(9_007_199_254_740_992), f(-1e-300), None,    raw("/w=="),  dec("0.1"),   date("2026-06-15"),  None,                                 dur("PT3600S"),         None,     s("c"), i(3)]),
        item("i09", vec![s("it's"),       i(i64::MAX),            f(2.5),      b(true),  raw("Ag=="),  dec("2.25"),  date("2026-01-10"),  at("2026-01-10T08:00:00Z"),           dur("PT60S"),           uid('9'), None,   i(2)]),
        item("i10", vec![s(""),           i(i64::MIN),            None,        b(false), None,         dec("-0.000001"), date("9999-12-31"), None,                              None,                   uid('a'), s("b"), i(1)]),
        item("i11", vec![s("Alpha"),      i(5),                   f(1.5),      None,     raw("AQA="),  dec("10"),    date("2026-12-25"),  at("2027-01-01T00:00:00Z"),           None,                   None,     s("a"), None]),
        item("i12", vec![None,            None,                   None,        None,     None,         None,         None,                None,                                 None,                   None,     None,   None]),
        //         label       weight  score    on
        tag("t1", vec![s("red"),   i(1),   f(0.5),  date("2026-01-01")]),
        tag("t2", vec![s("green"), i(2),   f(1.5),  date("2026-01-02")]),
        tag("t3", vec![s("blue"),  i(2),   None,    None]),
        tag("t4", vec![s("re>d"),  None,   f(0.5),  date("2026-01-01")]),
        tag("t5", vec![None,       i(3),   f(2.5),  None]),
        tag("t6", vec![s("a b"),   i(1),   None,    date("2026-03-01")]),
        tag("t7", vec![s("="),     None,   None,    None]),
        //           name                 level  active    joined
        owner("o1", vec![s("Ann"),          i(1),  b(true),  at("2025-01-01T00:00:00Z")]),
        owner("o2", vec![s("Bob"),          i(2),  b(false), at("2025-06-01T12:00:00Z")]),
        owner("o3", vec![s("Cy"),           i(2),  None,     None]),
        owner("o4", vec![None,              i(3),  b(true),  at("2025-01-01T00:00:00Z")]),
        owner("o5", vec![s("ann"),          None,  b(false), None]),
        owner("o6", vec![s("Dee <dee@x>"),  i(1),  b(true),  at("2026-01-01T00:00:00Z")]),
    ];

    let edge = |model, names: &[&'static str], key, from, to, values| Edge {
        model,
        key,
        from,
        to,
        props: props(key, names, values),
    };
    let links = |key, from, to, values| edge("LINKS", &LINKS, key, from, to, values);
    let tagged = |key, from, to, values| edge("TAGGED", &TAGGED, key, from, to, values);
    let owns = |key, from, to, values| edge("OWNS", &OWNS, key, from, to, values);
    let related = |key, from, to, values| edge("RELATED", &RELATED, key, from, to, values);
    #[rustfmt::skip]
    let edges = vec![
        //                           w      kind         score    since               ok
        links("l01", "i01", "i02", vec![i(1),  s("x"),      f(0.5),  date("2026-01-01"), b(true)]),
        links("l02", "i01", "i03", vec![i(2),  s("y"),      f(1.5),  date("2026-02-01"), b(false)]),
        links("l03", "i01", "i04", vec![i(2),  s("x"),      None,    None,               b(true)]),
        links("l04", "i02", "i05", vec![i(3),  None,        f(2.5),  date("2026-01-01"), None]),
        links("l05", "i03", "i05", vec![None,  s("y"),      f(0.5),  date("2025-12-31"), b(true)]),
        links("l06", "i04", "i05", vec![i(1),  s("z>"),     None,    date("2026-03-01"), b(false)]),
        links("l07", "i02", "i03", vec![i(5),  s("x"),      f(1.5),  None,               None]),
        links("l08", "i02", "i03", vec![i(1),  s("y"),      f(-1.0), date("2026-02-01"), b(false)]),
        links("l09", "i05", "i06", vec![i(2),  None,        f(2.5),  date("2026-01-01"), b(true)]),
        links("l10", "i06", "i05", vec![i(4),  s("x"),      None,    None,               b(true)]),
        links("l11", "i07", "i08", vec![None,  s("a b"),    f(0.5),  date("2026-04-01"), None]),
        links("l12", "i08", "i09", vec![i(3),  s("y"),      f(3.5),  None,               b(false)]),
        links("l13", "i09", "i07", vec![i(1),  s("x"),      None,    date("2026-02-01"), b(true)]),
        links("l14", "i06", "i07", vec![i(2),  None,        f(1.5),  date("2026-05-01"), None]),
        links("l15", "i10", "i10", vec![i(7),  s("self"),   f(0.0),  date("2026-01-01"), b(true)]),
        links("l16", "i09", "i01", vec![None,  s("x"),      f(2.5),  None,               b(false)]),
        links("l17", "i11", "i10", vec![i(5),  s("y"),      None,    date("2026-03-01"), b(true)]),
        links("l18", "i04", "i08", vec![i(3),  None,        f(-1.0), None,               None]),
        //                            w      note         amt
        tagged("g01", "i01", "t1", vec![i(1),  s("first"),  dec("1.5")]),
        tagged("g02", "i01", "t2", vec![i(2),  None,        dec("2")]),
        tagged("g03", "i02", "t1", vec![i(2),  s("a=b"),    None]),
        tagged("g04", "i03", "t1", vec![None,  s("second"), dec("1.5")]),
        tagged("g05", "i03", "t3", vec![i(3),  s("x y"),    dec("-1")]),
        tagged("g06", "i04", "t2", vec![i(1),  None,        dec("0.5")]),
        tagged("g07", "i05", "t4", vec![i(2),  s("first"),  None]),
        tagged("g08", "i06", "t4", vec![None,  s("~"),      dec("2")]),
        tagged("g09", "i07", "t5", vec![i(3),  None,        dec("10")]),
        tagged("g10", "i08", "t5", vec![i(1),  s("last"),   dec("1.5")]),
        tagged("g11", "i09", "t1", vec![i(2),  s("first"),  None]),
        tagged("g12", "i10", "t6", vec![None,  s("!="),     dec("0.5")]),
        //                          share        primary   dur
        owns("w01", "o1", "i01", vec![dec("0.5"),  b(true),  dur("PT60S")]),
        owns("w02", "o1", "i02", vec![dec("1"),    b(false), None]),
        owns("w03", "o2", "i02", vec![None,        b(true),  dur("PT30S")]),
        owns("w04", "o2", "i05", vec![dec("0.25"), None,     dur("PT60S")]),
        owns("w05", "o3", "i07", vec![dec("1"),    b(true),  None]),
        owns("w06", "o4", "i10", vec![dec("0.5"),  None,     dur("PT0S")]),
        owns("w07", "o5", "i01", vec![None,        b(false), dur("PT3600S")]),
        owns("w08", "o1", "i06", vec![dec("0.75"), b(true),  dur("PT30S")]),
        //                            w
        related("r01", "t1", "t2", vec![i(1)]),
        related("r02", "t2", "t1", vec![i(2)]),
        related("r03", "t3", "t3", vec![None]),
        related("r04", "t5", "t6", vec![i(1)]),
    ];

    Graph {
        node_models,
        edge_models,
        nodes,
        edges,
    }
}
