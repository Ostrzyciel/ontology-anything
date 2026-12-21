//! Reads a schema exported from auto-ontology-mcp into an [`OntologySchema`].
//!
//! Accepted shapes:
//! * an `export_ontology` document (`format: auto-ontology-mcp/v1`): every knowledge
//!   entity Term with a `spec` (built-in tables skipped), and database Terms with
//!   their mapped columns;
//! * the `export_ontology` tool reply that wraps it (`{"format": "json", "document": "..."}`);
//! * a list of `define_entity` arguments (`name`, `table`, `keys`, `columns`), or an
//!   object holding one under `entities` (the `entities` of our `auto_ontology_mcp` output).
//!
//! Columns become properties, `keys` (or `key`) become keys, `enum_values` (or `enum`)
//! stay enum values, `unit` stays the unit, and each `ref:<Entity>` column (or `type: ref`
//! with `ref: <Entity>`) becomes a relation type named after the column (`employer_id` ->
//! `EMPLOYER`), many-to-one unless the column or the export's join gives a `cardinality`.
//! A column's `unique`, `pattern`, `min` and `max`, and the `constraints` of a Term or of
//! the export's root, become schema constraints. A Term (or its `spec`) may also write
//! `subclass_of` / `is_a`, `disjoint_with`, `same_as` and `iri` as keys.
//!
//! Links between two entity Terms (the export's `term_relations`, or the `relations` of
//! a `save_concept` named after an entity in our own output) are schema too: `is_a`
//! becomes `subclass_of`, `disjoint_with` stays `disjoint_with`, `same_as` becomes `same_as` (Meta Ontology Lean writes its
//! checked mappings this way), and any other verb a relation type, named from its
//! `Relation type <NAME> from ...` description when our output wrote it. A `## Ontology`
//! section in an entity Term's body gives back the `iri` and `same_as` the user declared.
//! A declared key of the export's `relationships` (auto-ontology-mcp lists its name under
//! `constraints`, `lines(a, b) → pairs(x, y)`) between two entity tables is one relation
//! type: its pairs in the key's order in `key_columns`, a pair shared by two keys in
//! both, and a key with a rejected pair dropped. The `foreign_key` rule our own output
//! keeps on a Term puts `key_columns` back on its relation type.
//! The export's saved SQL (each Term's `kind: "query"` SQL attributes that are not
//! deprecated, and the `example_queries` with `sql`) becomes `saved_queries`, each with
//! its [`sql_fingerprint`], as auto-ontology-mcp grounds `validate_sql` on them (AOM-299).
//! What the export holds but this reader does not turn into schema (an unknown rule key,
//! a constraint the schema cannot check, a link to a type that is not there) is listed
//! in the warnings by kind and count, never dropped quietly.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{debug, info, warn};

use crate::serializer::auto_ontology_mcp::{ONTOLOGY_HEADING, RELATION_TYPE_PREFIX};

use super::{
    sql_fingerprint, EntityTypeDef, IriSource, KeyColumn, OntologySchema, PropertyDef,
    RelationTypeDef, SavedQuery, SchemaConstraint,
};

/// The `format` value of an auto-ontology-mcp export.
pub const EXPORT_FORMAT: &str = "auto-ontology-mcp/v1";

/// Unwraps the `export_ontology` tool reply, whose `document` is YAML or JSON text.
fn unwrap_reply(v: &Value) -> Option<Value> {
    let doc = v.get("document")?.as_str()?;
    let inner: Value = serde_json::from_str(doc)
        .ok()
        .or_else(|| serde_yaml::from_str(doc).ok())?;
    (inner.get("format").and_then(Value::as_str) == Some(EXPORT_FORMAT)).then_some(inner)
}

/// A JSON type the official `export_ontology.v1.schema.json` (AOM-304) gives a field.
#[derive(Clone, Copy)]
enum Ty {
    Str,
    StrOrNull,
    Arr,
    Obj,
    Bool,
}

impl Ty {
    fn fits(self, v: &Value) -> bool {
        match self {
            Ty::Str => v.is_string(),
            Ty::StrOrNull => v.is_string() || v.is_null(),
            Ty::Arr => v.is_array(),
            Ty::Obj => v.is_object(),
            Ty::Bool => v.is_boolean(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Ty::Str => "a string",
            Ty::StrOrNull => "a string or null",
            Ty::Arr => "an array",
            Ty::Obj => "an object",
            Ty::Bool => "a boolean",
        }
    }
}

/// Checks one object: each `required` key is there, and each `typed` key that is there
/// has its type. Appends `path.key: problem` lines; false when `v` is no object.
fn check_fields(
    v: &Value,
    path: &str,
    required: &[&str],
    typed: &[(&str, Ty)],
    out: &mut Vec<String>,
) -> bool {
    let Some(m) = v.as_object() else {
        out.push(format!("{path}: expected an object, got {}", json_kind(v)));
        return false;
    };
    for r in required {
        if !m.contains_key(*r) {
            out.push(format!("{path}.{r}: Field required"));
        }
    }
    for (k, ty) in typed {
        if let Some(x) = m.get(*k) {
            if !ty.fits(x) {
                out.push(format!(
                    "{path}.{k}: expected {}, got {}",
                    ty.name(),
                    json_kind(x)
                ));
            }
        }
    }
    true
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// The items of `v[key]` with their JSON paths, when it is an array.
fn items_at<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = (String, &'a Value)> {
    let key = key.to_string();
    v.get(&key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .map(move |(i, x)| (format!("{key}[{i}]"), x))
}

/// The entity a `ref` column points to: `type: ref` with `ref: <Entity>`, or `ref:<Entity>`.
fn ref_target(col: &Value) -> Option<(String, &'static str)> {
    let ty = col.get("type").and_then(Value::as_str)?;
    if let Some(t) = ty.strip_prefix("ref:") {
        return Some((t.trim().to_string(), "type"));
    }
    (ty == "ref").then(|| {
        (
            col.get("ref")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
            "ref",
        )
    })
}

/// A root list of the export: its key, required item keys and typed item keys.
type ListRule = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, Ty)],
);

/// What makes an `auto-ontology-mcp/v1` document break its official JSON Schema
/// (`export_ontology.v1.schema.json`, AOM-304) in a way the reader cares about, one
/// `json.path: problem` line each, as auto-ontology-mcp's `import_ontology` lists them
/// (`terms[3].spec.table: Field required`). Only `format` and `terms` are required at the
/// root and only `name` on a Term, so a v1 document from before AOM-304 stays valid; a
/// field that is there must have its type, a `spec` needs `table` and `columns`, a spec
/// column `name` and `type`, and a `ref` column must name a Term of the document.
/// Empty for any other shape.
pub fn export_problems(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if v.get("format").and_then(Value::as_str) != Some(EXPORT_FORMAT) {
        return out;
    }
    let arrays = [
        "tables",
        "relationships",
        "terms",
        "glossary",
        "example_queries",
        "term_relations",
        "known_entities",
        "retired_entities",
    ];
    let mut root: Vec<(&str, Ty)> = arrays.iter().map(|k| (*k, Ty::Arr)).collect();
    root.extend([
        ("exported_at", Ty::Str),
        ("datasource", Ty::Obj),
        ("records", Ty::Obj),
    ]);
    check_fields(v, "$", &["terms"], &root, &mut out);
    // `$.x` reads better as `x`, as import_ontology writes it.
    for line in &mut out {
        if let Some(rest) = line.strip_prefix("$.") {
            *line = rest.to_string();
        }
    }
    let names: HashSet<&str> = v
        .get("terms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    for (path, t) in items_at(v, "terms") {
        let typed = [
            ("name", Ty::Str),
            ("table", Ty::StrOrNull),
            ("status", Ty::Str),
            ("description", Ty::StrOrNull),
            ("synonyms", Ty::Arr),
            ("columns", Ty::Arr),
            ("sql_attributes", Ty::Arr),
            ("kind", Ty::Str),
            ("body", Ty::Str),
            ("spec", Ty::Obj),
            ("ontology", Ty::Obj),
        ];
        if !check_fields(t, &path, &["name"], &typed, &mut out) {
            continue;
        }
        let Some(spec) = t.get("spec").filter(|s| s.is_object()) else {
            continue;
        };
        let sp = format!("{path}.spec");
        let typed = [
            ("table", Ty::Str),
            ("columns", Ty::Arr),
            ("keys", Ty::Arr),
            ("label", Ty::StrOrNull),
        ];
        check_fields(spec, &sp, &["table", "columns"], &typed, &mut out);
        for (cp, c) in items_at(spec, "columns") {
            let cp = format!("{sp}.{cp}");
            let typed = [
                ("name", Ty::Str),
                ("type", Ty::Str),
                ("required", Ty::Bool),
                ("enum_values", Ty::Arr),
                ("ref", Ty::Str),
                ("ref_table", Ty::Str),
            ];
            if !check_fields(c, &cp, &["name", "type"], &typed, &mut out) {
                continue;
            }
            if let Some((target, field)) = ref_target(c) {
                if target.is_empty() {
                    out.push(format!("{cp}.{field}: ref column names no target entity"));
                } else if target != "*" && !names.contains(target.as_str()) {
                    out.push(format!(
                        "{cp}.{field}: no Term named `{target}` to refer to"
                    ));
                }
            }
        }
    }
    let lists: [ListRule; 6] = [
        (
            "relationships",
            &["source", "target"],
            &[
                ("source", Ty::Str),
                ("target", Ty::Str),
                ("cardinality", Ty::StrOrNull),
            ],
        ),
        (
            "term_relations",
            &["source", "relation", "target"],
            &[
                ("source", Ty::Str),
                ("relation", Ty::Str),
                ("target", Ty::Str),
            ],
        ),
        (
            "glossary",
            &["name"],
            &[("name", Ty::Str), ("definition", Ty::Str)],
        ),
        (
            "example_queries",
            &["question"],
            &[
                ("question", Ty::Str),
                ("sql", Ty::Str),
                ("note", Ty::StrOrNull),
            ],
        ),
        (
            "known_entities",
            &["type", "name"],
            &[
                ("type", Ty::Str),
                ("name", Ty::Str),
                ("aliases", Ty::Arr),
                ("keys", Ty::Obj),
            ],
        ),
        (
            "retired_entities",
            &["type", "name"],
            &[
                ("type", Ty::Str),
                ("name", Ty::Str),
                ("keys", Ty::Obj),
                ("status", Ty::Str),
            ],
        ),
    ];
    for (key, required, typed) in lists {
        for (path, x) in items_at(v, key) {
            check_fields(x, &path, required, typed, &mut out);
        }
    }
    out
}

/// At most this many `export_problems` lines reach `meta.warnings`; the rest are counted.
const MAX_PROBLEM_LINES: usize = 10;

/// `export_problems` as warning lines, each prefixed like the reader's other warnings.
fn problem_warnings(problems: &[String]) -> Vec<String> {
    let mut out: Vec<String> = problems
        .iter()
        .take(MAX_PROBLEM_LINES)
        .map(|p| format!("auto-ontology-mcp export: does not match export_ontology.v1: {p}"))
        .collect();
    if problems.len() > MAX_PROBLEM_LINES {
        out.push(format!(
            "auto-ontology-mcp export: {} more export_ontology.v1 problem(s) not listed",
            problems.len() - MAX_PROBLEM_LINES
        ));
    }
    out
}

fn is_define_entity(v: &Value) -> bool {
    v.get("name").is_some_and(Value::is_string)
        && v.get("columns").is_some_and(Value::is_array)
        && v.get("properties").is_none()
}

fn define_entity_list(v: &Value) -> Option<&Vec<Value>> {
    let list = match v {
        Value::Array(a) => a,
        Value::Object(m) => m.get("entities")?.as_array()?,
        _ => return None,
    };
    (!list.is_empty() && list.iter().all(is_define_entity)).then_some(list)
}

/// True when `v` is one of the auto-ontology-mcp shapes this module reads.
pub fn looks_like_aom_schema(v: &Value) -> bool {
    v.get("format").and_then(Value::as_str) == Some(EXPORT_FORMAT)
        || unwrap_reply(v).is_some()
        || define_entity_list(v).is_some()
}

fn prop_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "integer" | "int" => "integer",
        "number" | "float" | "real" => "number",
        "boolean" | "bool" => "boolean",
        "date" => "date",
        "datetime" => "datetime",
        _ => "string",
    }
}

/// `employer_id` -> `EMPLOYER`, `leadsProject` -> `LEADS_PROJECT`.
fn relation_name(column: &str) -> String {
    let base = column.strip_suffix("_id").unwrap_or(column);
    let mut out = String::new();
    let mut prev_lower = false;
    for c in base.chars() {
        if c.is_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        if c.is_alphanumeric() {
            out.extend(c.to_uppercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "REFERS_TO".to_string()
    } else {
        out
    }
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// A string or a list of strings, as a list.
fn str_or_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(_)) => opt_str(v).into_iter().collect(),
        _ => str_list(v),
    }
}

/// Keys a column may carry: what auto-ontology-mcp writes, plus the rules this reader
/// keeps (`enum_values` / `enum`, `unit`, `unique`, `pattern`, `min`, `max`, `key`,
/// `constraints`, `iri`, `same_as`, `subclass_of`, `disjoint_with`, `cardinality` on a
/// ref column, and a Term column's `synonyms`, kept as the property's aliases). Any other
/// key is reported as not read.
const COLUMN_KEYS: &[&str] = &[
    "name",
    "column",
    "type",
    "display_name",
    "description",
    "required",
    "ref",
    "ref_table",
    "default",
    "enum_values",
    "enum",
    "unit",
    "unique",
    "pattern",
    "min",
    "max",
    "cardinality",
    "key",
    "constraints",
    "iri",
    "same_as",
    "subclass_of",
    "disjoint_with",
    "synonyms",
];

/// Keys an entity Term, its `spec` or a `define_entity` item may carry, rules included
/// (`subclass_of` / `is_a`, `disjoint_with`, `same_as`, `iri`, `keys` / `key`,
/// `constraints`, `ontology`). Any other key is reported as not read.
const TERM_KEYS: &[&str] = &[
    "name",
    "description",
    "synonyms",
    "kind",
    "status",
    "table",
    "columns",
    "sql_attributes",
    "spec",
    "body",
    "label",
    "builtin",
    "delete",
    "force",
    "keys",
    "key",
    "subclass_of",
    "is_a",
    "disjoint_with",
    "same_as",
    "iri",
    "constraints",
    "ontology",
];

/// Keys accepted inside an AOM-187 `ontology` block on a Term, its `spec`, or `define_entity`.
const ONTOLOGY_KEYS: &[&str] = &[
    "subclass_of",
    "is_a",
    "disjoint_with",
    "cardinality",
    "enum",
    "key",
    "keys",
    "unit",
    "constraints",
    "iri",
    "same_as",
];

fn opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Pushes a single constraint object or a list of constraints onto `out`. When `default_target`
/// is set (a column constraint) and the object names no target/on/column/property, injects it.
fn push_constraints(
    owner: &str,
    default_target: Option<&str>,
    val: &Value,
    out: &mut Vec<(String, Value)>,
) {
    match val {
        Value::Null => {}
        Value::Array(arr) => {
            for item in arr {
                push_constraints(owner, default_target, item, out);
            }
        }
        Value::Object(map) => {
            let mut m = map.clone();
            if let Some(t) = default_target {
                let has_target = ["target", "on", "column", "property"]
                    .iter()
                    .any(|k| m.get(*k).is_some_and(|v| !v.is_null()));
                if !has_target {
                    m.insert("target".into(), Value::String(t.to_string()));
                }
            }
            out.push((owner.to_string(), Value::Object(m)));
        }
        other => out.push((owner.to_string(), other.clone())),
    }
}

/// Parses a ref column's `cardinality`: either a string (`"one_to_one"`, ...) or an
/// AOM-187 object (`{"min": m, "max": n}`). Returns the relation's cardinality string and
/// an optional `relation_count` constraint when `min` and/or `max` are given.
fn parse_ref_cardinality(
    owner: &str,
    rel_name: &str,
    val: Option<&Value>,
) -> (String, Option<(String, Value)>) {
    match val {
        Some(Value::String(s)) if !s.trim().is_empty() => (s.trim().to_string(), None),
        Some(Value::Object(m)) => {
            let min = m.get("min").and_then(Value::as_u64);
            let max = m.get("max").and_then(Value::as_u64);
            let card = match max {
                Some(n) if n > 1 => "many_to_many".to_string(),
                _ => "many_to_one".to_string(),
            };
            let rc = if min.is_some() || max.is_some() {
                let mut params = serde_json::Map::new();
                params.insert("relation".into(), Value::String(rel_name.to_string()));
                if let Some(lo) = min {
                    params.insert("min".into(), json!(lo));
                }
                if let Some(hi) = max {
                    params.insert("max".into(), json!(hi));
                }
                Some((
                    owner.to_string(),
                    json!({"kind": "relation_count", "target": owner, "params": params}),
                ))
            } else {
                None
            };
            (card, rc)
        }
        _ => ("many_to_one".to_string(), None),
    }
}

/// One entity from `name`, `description`, `synonyms`, `keys` and typed `columns`
/// (`define_entity` arguments, or an export's `spec`). Ref columns go to `rels`.
fn entity_from_columns(
    name: &str,
    description: Option<String>,
    synonyms: Vec<String>,
    mut keys: Vec<String>,
    columns: &[Value],
    rels: &mut Vec<RelationTypeDef>,
    constraints: &mut Vec<(String, Value)>,
    unread: &mut Unread,
) -> EntityTypeDef {
    let mut properties = BTreeMap::new();
    for c in columns {
        let Some(col) = opt_str(c.get("name").or_else(|| c.get("column"))) else {
            continue;
        };
        if col == "id" || col.starts_with('_') {
            continue;
        }
        for k in c.as_object().into_iter().flat_map(|m| m.keys()) {
            if !COLUMN_KEYS.contains(&k.as_str()) {
                unread.add("column rule keys", format!("{name}.{col}.{k}"));
            }
        }
        let raw_type = c.get("type").and_then(Value::as_str).unwrap_or("text");
        let target = raw_type
            .strip_prefix("ref:")
            .map(str::trim)
            .map(str::to_string)
            .or_else(|| (raw_type == "ref").then(|| opt_str(c.get("ref"))).flatten());
        let description = opt_str(c.get("description")).or_else(|| opt_str(c.get("display_name")));
        if let Some(target) = target.filter(|t| !t.is_empty()) {
            let rel = relation_name(&col);
            let (card, rc) = parse_ref_cardinality(name, &rel, c.get("cardinality"));
            if let Some(rc) = rc {
                constraints.push(rc);
            }
            let iri = opt_str(c.get("iri"));
            let iri_source = iri.as_ref().map(|_| IriSource::User);
            let same_as = str_or_list(c.get("same_as"));
            let subclass_of = opt_str(c.get("subclass_of"));
            if !rels
                .iter()
                .any(|r| r.name == rel && r.source == name && r.target == target)
            {
                rels.push(RelationTypeDef {
                    aliases: Vec::new(),
                    roles: Default::default(),
                    name: rel.clone(),
                    description,
                    source: name.to_string(),
                    target,
                    properties: BTreeMap::new(),
                    cardinality: Some(card),
                    iri,
                    iri_source,
                    same_as,
                    subclass_of,
                    disjoint_with: Vec::new(),
                    key_columns: Vec::new(),
                    key_name: None,
                    label: None,
                    separator: None,
                });
            }
            if let Some(cons) = c.get("constraints") {
                push_constraints(&rel, None, cons, constraints);
            }
            continue;
        }
        if c.get("key").and_then(Value::as_bool) == Some(true) && !keys.contains(&col) {
            keys.push(col.clone());
        }
        // Column rules the schema keeps as constraints on `Type.column`.
        if c.get("unique").and_then(Value::as_bool) == Some(true) {
            constraints.push((name.to_string(), json!({"kind": "unique", "target": col})));
        }
        if let Some(p) = c.get("pattern").filter(|p| !p.is_null()) {
            constraints.push((
                name.to_string(),
                json!({"kind": "pattern", "target": col, "params": {"pattern": p}}),
            ));
        }
        let (min, max) = (
            c.get("min").filter(|v| !v.is_null()),
            c.get("max").filter(|v| !v.is_null()),
        );
        if min.is_some() || max.is_some() {
            let mut params = serde_json::Map::new();
            if let Some(v) = min {
                params.insert("min".into(), v.clone());
            }
            if let Some(v) = max {
                params.insert("max".into(), v.clone());
            }
            constraints.push((
                name.to_string(),
                json!({"kind": "range", "target": col, "params": params}),
            ));
        }
        if let Some(cons) = c.get("constraints") {
            push_constraints(name, Some(&col), cons, constraints);
        }
        properties.insert(
            col,
            PropertyDef {
                prop_type: prop_type(raw_type).to_string(),
                required: c.get("required").and_then(Value::as_bool).unwrap_or(false),
                description,
                enum_values: c
                    .get("enum_values")
                    .or_else(|| c.get("enum"))
                    .and_then(|e| {
                        e.as_array().map(|a| {
                            a.iter()
                                .filter_map(|x| match x {
                                    Value::String(s) => Some(s.clone()),
                                    Value::Null => None,
                                    other => Some(other.to_string()),
                                })
                                .collect()
                        })
                    }),
                unit: opt_str(c.get("unit")),
                aliases: str_list(c.get("synonyms")),
            },
        );
    }
    let (keys, missing): (Vec<String>, Vec<String>) =
        keys.into_iter().partition(|k| properties.contains_key(k));
    for k in missing {
        unread.add("keys naming no column", format!("{name}.{k}"));
    }
    EntityTypeDef {
        name: name.to_string(),
        description,
        properties,
        keys,
        synonyms,
        iri: None,
        iri_source: None,
        same_as: Vec::new(),
        subclass_of: None,
        disjoint_with: Vec::new(),
        partition_key: Vec::new(),
        implied_name: false,
        related_synonyms: Vec::new(),
        broad_synonyms: Vec::new(),
        narrow_synonyms: Vec::new(),
        label: None,
    }
}

/// A typed link from one Term to another, as `term_relations` or `save_concept` hold it.
struct Link {
    source: String,
    relation: String,
    target: String,
    description: Option<String>,
}

fn links_of(source: &str, relations: Option<&Value>, out: &mut Vec<Link>) {
    for r in relations.and_then(Value::as_array).into_iter().flatten() {
        let (Some(relation), Some(target)) = (opt_str(r.get("relation")), opt_str(r.get("target")))
        else {
            continue;
        };
        let source = opt_str(r.get("source")).unwrap_or_else(|| source.to_string());
        out.push(Link {
            source,
            relation,
            target,
            description: opt_str(r.get("description")),
        });
    }
}

fn looks_like_iri(s: &str) -> bool {
    s.contains("://") || s.starts_with("urn:")
}

/// `iri` and `same_as` lines of a body's `## Ontology` section.
fn body_iris(body: &str) -> (Option<String>, Vec<String>) {
    let (mut iri, mut same_as) = (None, Vec::new());
    let mut inside = false;
    for line in body.lines() {
        let t = line.trim();
        if t.starts_with("## ") {
            inside = t == ONTOLOGY_HEADING;
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(v) = t
            .strip_prefix("- IRI:")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            iri.get_or_insert_with(|| v.to_string());
        } else if let Some(v) = t
            .strip_prefix("- Same as:")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            same_as.push(v.to_string());
        }
    }
    (iri, same_as)
}

/// Counts of what was in the export but not read, by kind.
#[derive(Default)]
struct Unread(Vec<(&'static str, Vec<String>)>);

impl Unread {
    fn add(&mut self, kind: &'static str, item: String) {
        match self.0.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, items)) => items.push(item),
            None => self.0.push((kind, vec![item])),
        }
    }

    fn warnings(self) -> Vec<String> {
        self.0
            .into_iter()
            .map(|(kind, items)| {
                let shown: Vec<&str> = items.iter().take(5).map(String::as_str).collect();
                let more = if items.len() > shown.len() {
                    "; ..."
                } else {
                    ""
                };
                format!(
                    "auto-ontology-mcp export: {kind} not read ({}): {}{more}",
                    items.len(),
                    shown.join("; ")
                )
            })
            .collect()
    }
}

/// Applies an AOM-187 `ontology` block (on a Term, its `spec`, or `define_entity`).
fn apply_ontology_block(
    et: &mut EntityTypeDef,
    ont: &Value,
    rels: &mut [RelationTypeDef],
    links: &mut Vec<Link>,
    constraints: &mut Vec<(String, Value)>,
    unread: &mut Unread,
) {
    let Some(map) = ont.as_object() else {
        return;
    };
    for k in map.keys() {
        if !ONTOLOGY_KEYS.contains(&k.as_str()) {
            unread.add("entity rule keys", format!("{}.ontology.{k}", et.name));
        }
    }
    for (key, relation) in [
        ("subclass_of", "is_a"),
        ("is_a", "is_a"),
        ("disjoint_with", "disjoint_with"),
        ("same_as", "same_as"),
    ] {
        for target in str_or_list(map.get(key)) {
            links.push(Link {
                source: et.name.clone(),
                relation: relation.to_string(),
                target,
                description: None,
            });
        }
    }
    if let Some(iri) = opt_str(map.get("iri")) {
        if et.iri.is_none() {
            et.iri = Some(iri);
            et.iri_source = Some(IriSource::User);
        }
    }
    for k in str_or_list(map.get("key"))
        .into_iter()
        .chain(str_or_list(map.get("keys")))
    {
        if et.properties.contains_key(&k) && !et.keys.contains(&k) {
            et.keys.push(k);
        }
    }
    if let Some(en) = map.get("enum").filter(|v| !v.is_null()) {
        if let Some(em) = en.as_object() {
            for (col, vals) in em {
                let Some(arr) = vals.as_array() else {
                    unread.add("ontology enum", format!("{}.{col}", et.name));
                    continue;
                };
                if let Some(prop) = et.properties.get_mut(col) {
                    if prop.enum_values.is_none() {
                        prop.enum_values = Some(
                            arr.iter()
                                .filter_map(|x| match x {
                                    Value::String(s) => Some(s.clone()),
                                    Value::Null => None,
                                    other => Some(other.to_string()),
                                })
                                .collect(),
                        );
                    }
                } else {
                    unread.add("ontology enum", format!("{}.{col}", et.name));
                }
            }
        } else {
            unread.add("ontology enum", format!("{}: {en}", et.name));
        }
    }
    if let Some(un) = map.get("unit").filter(|v| !v.is_null()) {
        if let Some(um) = un.as_object() {
            for (col, uval) in um {
                if let (Some(prop), Some(u)) = (et.properties.get_mut(col), opt_str(Some(uval))) {
                    if prop.unit.is_none() {
                        prop.unit = Some(u);
                    }
                } else {
                    unread.add("ontology unit", format!("{}.{col}", et.name));
                }
            }
        } else {
            unread.add("ontology unit", format!("{}: {un}", et.name));
        }
    }
    if let Some(card) = map.get("cardinality").filter(|v| !v.is_null()) {
        if let Some(cm) = card.as_object() {
            for (col_or_rel, cval) in cm {
                let rel_cand = relation_name(col_or_rel);
                if let Some(rel) = rels
                    .iter_mut()
                    .find(|r| r.source == et.name && (r.name == *col_or_rel || r.name == rel_cand))
                {
                    let (c_str, rc) = parse_ref_cardinality(&et.name, &rel.name, Some(cval));
                    if super::Cardinality::parse(&c_str).is_some() {
                        rel.cardinality = Some(c_str);
                    }
                    if let Some(rc) = rc {
                        constraints.push(rc);
                    }
                } else {
                    unread.add("ontology cardinality", format!("{}.{col_or_rel}", et.name));
                }
            }
        } else {
            unread.add("ontology cardinality", format!("{}: {card}", et.name));
        }
    }
    if let Some(cons) = map.get("constraints") {
        push_constraints(&et.name, None, cons, constraints);
    }
}

/// The rules an entity Term, its `spec` or a `define_entity` item writes as keys:
/// `subclass_of` / `is_a`, `disjoint_with` and `same_as` become links (checked with the
/// export's own links in [`apply_links`]), `iri` the type's IRI, `ontology` the AOM-187
/// ontology block, and `constraints` go to `constraints` with this type as their owner.
/// Unknown keys are reported in `unread`.
fn term_rules(
    et: &mut EntityTypeDef,
    obj: &Value,
    rels: &mut [RelationTypeDef],
    links: &mut Vec<Link>,
    constraints: &mut Vec<(String, Value)>,
    unread: &mut Unread,
) {
    let Some(map) = obj.as_object() else {
        return;
    };
    for k in map.keys() {
        if !TERM_KEYS.contains(&k.as_str()) {
            unread.add("entity rule keys", format!("{}.{k}", et.name));
        }
    }
    for (key, relation) in [
        ("subclass_of", "is_a"),
        ("is_a", "is_a"),
        ("disjoint_with", "disjoint_with"),
        ("same_as", "same_as"),
    ] {
        for target in str_or_list(map.get(key)) {
            links.push(Link {
                source: et.name.clone(),
                relation: relation.to_string(),
                target,
                description: None,
            });
        }
    }
    if let Some(iri) = opt_str(map.get("iri")) {
        if et.iri.is_none() {
            et.iri = Some(iri);
            et.iri_source = Some(IriSource::User);
        }
    }
    if let Some(cons) = map.get("constraints") {
        push_constraints(&et.name, None, cons, constraints);
    }
    if let Some(ont) = map.get("ontology").filter(|v| !v.is_null()) {
        apply_ontology_block(et, ont, rels, links, constraints, unread);
    }
}

/// Turns `(owner, {kind, target, params})` pairs — or AOM-187 shorthand constraint objects
/// (`{"pattern": "...", "on": "email"}`, `{"min": 0, "max": 100}`, `{"unique": true}`) —
/// into constraints the schema checks. A target without a type is the owner's (`email` on
/// `Person` -> `Person.email`); keys beside `kind` and `target` are the params when `params`
/// is absent. A constraint the schema cannot hold (unknown kind, unknown type, free text)
/// is reported instead of dropped quietly.
fn read_constraints(schema: &mut OntologySchema, raw: Vec<(String, Value)>, unread: &mut Unread) {
    let entity_names: HashSet<String> =
        schema.entity_types.iter().map(|e| e.name.clone()).collect();
    let rel_names: HashSet<String> = schema
        .relation_types
        .iter()
        .map(|r| r.name.clone())
        .collect();
    let named = |t: &str| entity_names.contains(t) || rel_names.contains(t);
    let resolve_target = |owner: &str, raw_target: String| -> String {
        if raw_target.contains('.') || named(&raw_target) || owner.is_empty() {
            raw_target
        } else {
            format!("{owner}.{raw_target}")
        }
    };
    for (owner, c) in raw {
        let Some(obj) = c.as_object() else {
            unread.add("constraints", format!("{owner}: {c}"));
            continue;
        };
        // A multi-column key our `auto_ontology_mcp` output kept on the source Term: its
        // pairs and name go back on the relation type it belongs to.
        if opt_str(obj.get("kind")).as_deref() == Some("foreign_key") {
            if !restore_key(schema, &owner, obj.get("params").unwrap_or(&Value::Null)) {
                unread.add("constraints", format!("{owner}: {c}"));
            }
            continue;
        }
        // A relation type's declared iri, same_as, subclass_of and disjoint_with our output
        // kept on its source Term: back on the relation type.
        if opt_str(obj.get("kind")).as_deref() == Some("relation_type") {
            if !restore_relation_type(schema, &owner, obj) {
                unread.add("constraints", format!("{owner}: {c}"));
            }
            continue;
        }
        // The partition key our output kept on the Term (AOM-243): back on the type.
        if opt_str(obj.get("kind")).as_deref() == Some("partition_key") {
            let parts = obj
                .get("params")
                .map(|p| str_or_list(p.get("properties")))
                .unwrap_or_default();
            let target = opt_str(obj.get("target")).unwrap_or_else(|| owner.clone());
            match schema.entity_types.iter_mut().find(|e| e.name == target) {
                Some(et) if !parts.is_empty() => et.partition_key = parts,
                _ => unread.add("constraints", format!("{owner}: {c}")),
            }
            continue;
        }
        let default_target = opt_str(obj.get("target"))
            .or_else(|| opt_str(obj.get("on")))
            .or_else(|| opt_str(obj.get("column")))
            .or_else(|| opt_str(obj.get("property")))
            .unwrap_or_else(|| owner.clone());

        let mut parsed: Vec<SchemaConstraint> = Vec::new();
        if let Some(kind) = opt_str(obj.get("kind").or_else(|| obj.get("type"))) {
            let target = resolve_target(&owner, default_target);
            let params = match obj.get("params") {
                Some(p) => p.clone(),
                None => {
                    let rest: serde_json::Map<String, Value> = obj
                        .iter()
                        .filter(|(k, _)| {
                            !["kind", "type", "target", "on", "column", "property"]
                                .contains(&k.as_str())
                        })
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    if rest.is_empty() {
                        Value::Null
                    } else {
                        Value::Object(rest)
                    }
                }
            };
            parsed.push(SchemaConstraint {
                kind,
                target,
                params,
            });
        } else {
            // AOM-187 shorthand objects without `kind` / `type`.
            if let Some(p) = obj.get("pattern").filter(|v| !v.is_null()) {
                parsed.push(SchemaConstraint {
                    kind: "pattern".into(),
                    target: resolve_target(&owner, default_target.clone()),
                    params: json!({"pattern": p}),
                });
            }
            let min = obj.get("min").filter(|v| !v.is_null());
            let max = obj.get("max").filter(|v| !v.is_null());
            if min.is_some() || max.is_some() {
                if let Some(rel) = opt_str(obj.get("relation")) {
                    let mut params = serde_json::Map::new();
                    params.insert("relation".into(), Value::String(rel));
                    if let Some(v) = min {
                        params.insert("min".into(), v.clone());
                    }
                    if let Some(v) = max {
                        params.insert("max".into(), v.clone());
                    }
                    if let Some(d) = opt_str(obj.get("direction")) {
                        params.insert("direction".into(), Value::String(d));
                    }
                    parsed.push(SchemaConstraint {
                        kind: "relation_count".into(),
                        target: resolve_target(&owner, default_target.clone()),
                        params: Value::Object(params),
                    });
                } else {
                    let mut params = serde_json::Map::new();
                    if let Some(v) = min {
                        params.insert("min".into(), v.clone());
                    }
                    if let Some(v) = max {
                        params.insert("max".into(), v.clone());
                    }
                    parsed.push(SchemaConstraint {
                        kind: "range".into(),
                        target: resolve_target(&owner, default_target.clone()),
                        params: Value::Object(params),
                    });
                }
            }
            if let Some(u) = obj.get("unique").filter(|v| !v.is_null()) {
                match u {
                    Value::Bool(true) => parsed.push(SchemaConstraint {
                        kind: "unique".into(),
                        target: resolve_target(&owner, default_target.clone()),
                        params: Value::Null,
                    }),
                    Value::String(s) if !s.trim().is_empty() => parsed.push(SchemaConstraint {
                        kind: "unique".into(),
                        target: resolve_target(&owner, s.trim().to_string()),
                        params: Value::Null,
                    }),
                    _ => {}
                }
            }
            if let Some(r) = obj.get("required").filter(|v| !v.is_null()) {
                match r {
                    Value::Bool(true) => parsed.push(SchemaConstraint {
                        kind: "required".into(),
                        target: resolve_target(&owner, default_target.clone()),
                        params: Value::Null,
                    }),
                    Value::String(s) if !s.trim().is_empty() => parsed.push(SchemaConstraint {
                        kind: "required".into(),
                        target: resolve_target(&owner, s.trim().to_string()),
                        params: Value::Null,
                    }),
                    _ => {}
                }
            }
            if let Some(vals) = obj
                .get("enum")
                .or_else(|| obj.get("values"))
                .filter(|v| v.is_array())
            {
                parsed.push(SchemaConstraint {
                    kind: "enum".into(),
                    target: resolve_target(&owner, default_target.clone()),
                    params: json!({"values": vals}),
                });
            }
            if obj.get("irreflexive").and_then(Value::as_bool) == Some(true) {
                parsed.push(SchemaConstraint {
                    kind: "irreflexive".into(),
                    target: resolve_target(&owner, default_target.clone()),
                    params: Value::Null,
                });
            }
            if let Some(card) = opt_str(obj.get("cardinality")) {
                parsed.push(SchemaConstraint {
                    kind: "cardinality".into(),
                    target: resolve_target(&owner, default_target.clone()),
                    params: json!({"cardinality": card}),
                });
            }
        }
        if parsed.is_empty() {
            unread.add("constraints", format!("{owner}: {c}"));
            continue;
        }
        for sc in parsed {
            match schema.check_constraint(&sc, &entity_names, &rel_names) {
                Ok(()) if !schema.constraints.contains(&sc) => schema.constraints.push(sc),
                Ok(()) => {}
                Err(e) => unread.add("constraints", e.to_string()),
            }
        }
    }
}

/// Puts the `iri`, `same_as`, `subclass_of` and `disjoint_with` of a `relation_type`
/// constraint on the relation type `target` from `owner`; false when there is no such
/// relation type or the entry declares none of them. A parent or disjoint relation the
/// export has no column for becomes an open `* -> *` relation type, as for a `ref:` column's
/// `subclass_of`, so `OntologySchema::validate()` accepts the link.
fn restore_relation_type(
    schema: &mut OntologySchema,
    owner: &str,
    obj: &serde_json::Map<String, Value>,
) -> bool {
    let Some(target) = opt_str(obj.get("target")) else {
        return false;
    };
    let params = obj.get("params").unwrap_or(&Value::Null);
    let iri = opt_str(params.get("iri"));
    let same_as = str_or_list(params.get("same_as"));
    let subclass_of = opt_str(params.get("subclass_of")).filter(|p| *p != target);
    let disjoint_with: Vec<String> = str_or_list(params.get("disjoint_with"))
        .into_iter()
        .filter(|d| *d != target)
        .collect();
    if iri.is_none() && same_as.is_empty() && subclass_of.is_none() && disjoint_with.is_empty() {
        return false;
    }
    let Some(rt) = schema
        .relation_types
        .iter_mut()
        .find(|r| r.name == target && (r.source == owner || owner.is_empty()))
    else {
        return false;
    };
    if let Some(iri) = iri {
        rt.iri = Some(iri);
        rt.iri_source = Some(IriSource::User);
    }
    for s in same_as {
        if !rt.same_as.contains(&s) {
            rt.same_as.push(s);
        }
    }
    if subclass_of.is_some() {
        rt.subclass_of = subclass_of.clone();
    }
    for d in &disjoint_with {
        if !rt.disjoint_with.contains(d) {
            rt.disjoint_with.push(d.clone());
        }
    }
    let missing: Vec<String> = subclass_of
        .into_iter()
        .chain(disjoint_with)
        .filter(|n| !n.trim().is_empty())
        .collect();
    for name in missing {
        if schema.relation_types.iter().any(|r| r.name == name) {
            continue;
        }
        debug!(relation_type = %name, "open relation type added for a restored relation_type link");
        schema.relation_types.push(RelationTypeDef {
            aliases: Vec::new(),
            roles: Default::default(),
            name,
            description: None,
            source: "*".into(),
            target: "*".into(),
            properties: BTreeMap::new(),
            cardinality: None,
            iri: None,
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: None,
            disjoint_with: Vec::new(),
            key_columns: Vec::new(),
            key_name: None,
            label: None,
            separator: None,
        });
    }
    true
}

/// Puts a `foreign_key` constraint's `key_columns` and name (`constraints[0]`) on the
/// relation type of `owner` named by `params.relation`; false when there is none.
fn restore_key(schema: &mut OntologySchema, owner: &str, params: &Value) -> bool {
    let Some(rel) = opt_str(params.get("relation")) else {
        return false;
    };
    let Ok(cols) = serde_json::from_value::<Vec<KeyColumn>>(params["key_columns"].clone()) else {
        return false;
    };
    let Some(rt) = schema
        .relation_types
        .iter_mut()
        .find(|r| r.name == rel && (r.source == owner || owner.is_empty()))
    else {
        return false;
    };
    if cols.is_empty() {
        return false;
    }
    rt.key_columns = cols;
    rt.key_name = str_or_list(params.get("constraints"))
        .into_iter()
        .next()
        .or_else(|| opt_str(params.get("key_name")));
    true
}

/// The pairs of each declared key of an export's `relationships`, in the key's column
/// order: auto-ontology-mcp lists the key names a pair belongs to under `constraints`
/// (`lines(a, b) → pairs(x, y)`), and a pair shared by two keys (`tenant_id`) under both.
struct DeclaredKey {
    name: String,
    /// (`table.column`, `table.column`, cardinality)
    pairs: Vec<(String, String, Option<String>)>,
}

/// The source columns a key name lists, `a, b` of `lines(a, b) → pairs(x, y)`.
fn key_source_columns(name: &str) -> Vec<String> {
    let Some((src, _)) = name.split_once('\u{2192}') else {
        return Vec::new();
    };
    let (Some(open), Some(close)) = (src.find('('), src.rfind(')')) else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    src[open + 1..close]
        .split(',')
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

/// `public.lines.a` -> (`public.lines`, `a`).
fn split_column(side: &str) -> (&str, &str) {
    side.rsplit_once('.').unwrap_or(("", side))
}

/// One relation type per declared key whose two tables are entity types; the pairs of a
/// key with an end outside them are reported as `table relationships`.
fn relations_from_keys(
    keys: Vec<DeclaredKey>,
    entity_of_table: &HashMap<String, String>,
    relation_types: &mut Vec<RelationTypeDef>,
    unread: &mut Unread,
) {
    let mut used: HashSet<String> = relation_types.iter().map(|r| r.name.clone()).collect();
    for mut key in keys {
        // Position in the key: the order its name lists the source columns in.
        let order = key_source_columns(&key.name);
        key.pairs.sort_by_key(|(src, ..)| {
            order
                .iter()
                .position(|c| c == split_column(src).1)
                .unwrap_or(usize::MAX)
        });
        let (src_table, _) = split_column(&key.pairs[0].0);
        let (dst_table, _) = split_column(&key.pairs[0].1);
        let same_ends = key
            .pairs
            .iter()
            .all(|(s, d, _)| split_column(s).0 == src_table && split_column(d).0 == dst_table);
        let (Some(source), Some(target)) = (
            entity_of_table.get(src_table),
            entity_of_table.get(dst_table),
        ) else {
            for (s, d, _) in &key.pairs {
                unread.add("table relationships", format!("{s} = {d}"));
            }
            continue;
        };
        if !same_ends {
            unread.add("keys over more than two tables", key.name);
            continue;
        }
        let composite = key.pairs.len() > 1;
        let base = if composite {
            super::turtle::upper_snake(dst_table.rsplit('.').next().unwrap_or(dst_table))
        } else {
            relation_name(split_column(&key.pairs[0].0).1)
        };
        let mut name = base.clone();
        if !used.insert(name.clone()) {
            let prefixed = format!(
                "{}_{base}",
                super::turtle::upper_snake(src_table.rsplit('.').next().unwrap_or(src_table))
            );
            name = prefixed.clone();
            let mut n = 2usize;
            while !used.insert(name.clone()) {
                name = format!("{prefixed}_{n}");
                n += 1;
            }
        }
        let cardinality = key.pairs[0]
            .2
            .clone()
            .filter(|c| super::Cardinality::parse(c).is_some())
            .or_else(|| Some("many_to_one".into()));
        let key_columns: Vec<KeyColumn> = if composite {
            key.pairs
                .iter()
                .map(|(s, d, _)| KeyColumn {
                    source: split_column(s).1.to_string(),
                    target: split_column(d).1.to_string(),
                })
                .collect()
        } else {
            Vec::new()
        };
        relation_types.push(RelationTypeDef {
            aliases: Vec::new(),
            roles: Default::default(),
            name,
            description: None,
            source: source.clone(),
            target: target.clone(),
            properties: BTreeMap::new(),
            cardinality,
            iri: None,
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: None,
            disjoint_with: Vec::new(),
            key_name: composite.then(|| key.name.clone()),
            label: None,
            key_columns,
            separator: None,
        });
    }
}

/// Turns links between entity types into `subclass_of`, `same_as` and relation types,
/// and body sections into IRIs; everything else is counted in `unread`.
fn apply_links(
    entity_types: &mut [EntityTypeDef],
    relation_types: &mut Vec<RelationTypeDef>,
    links: Vec<Link>,
    bodies: &HashMap<String, String>,
    unread: &mut Unread,
) {
    let types: HashSet<String> = entity_types.iter().map(|e| e.name.clone()).collect();
    for et in entity_types.iter_mut() {
        if let Some(body) = bodies.get(&et.name) {
            let (iri, same_as) = body_iris(body);
            if et.iri.is_none() && iri.is_some() {
                et.iri = iri;
                et.iri_source = Some(IriSource::User);
            }
            for s in same_as {
                if !et.same_as.contains(&s) {
                    et.same_as.push(s);
                }
            }
        }
    }
    for l in links {
        let text = format!("{} {} {}", l.source, l.relation, l.target);
        let Some(et) = entity_types.iter_mut().find(|e| e.name == l.source) else {
            unread.add("term_relations from a concept", text);
            continue;
        };
        let target_is_type = types.contains(&l.target);
        let is_wildcard_rel_type = l.target == "*"
            && l.description
                .as_deref()
                .is_some_and(|d| d.starts_with(RELATION_TYPE_PREFIX));
        match l.relation.as_str() {
            "is_a" | "subclass_of" if target_is_type && l.target != et.name => {
                match &et.subclass_of {
                    None => et.subclass_of = Some(l.target),
                    Some(p) if *p == l.target => {}
                    Some(_) => unread.add("second is_a of an entity type", text),
                }
            }
            "disjoint_with" if target_is_type && l.target != et.name => {
                if !et.disjoint_with.contains(&l.target) {
                    et.disjoint_with.push(l.target);
                }
            }
            "disjoint_with" => unread.add("disjoint_with naming no other entity type", text),
            "same_as" if target_is_type || looks_like_iri(&l.target) => {
                if l.target != et.name && !et.same_as.contains(&l.target) {
                    et.same_as.push(l.target);
                }
            }
            "overlaps" if target_is_type => {
                unread.add("overlaps class mappings", text);
            }
            _ if target_is_type || is_wildcard_rel_type => {
                let name = l
                    .description
                    .as_deref()
                    .and_then(|d| d.strip_prefix(RELATION_TYPE_PREFIX))
                    .and_then(|d| d.split(" from ").next())
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| relation_name(&l.relation));
                if !relation_types
                    .iter()
                    .any(|r| r.name == name && r.source == l.source && r.target == l.target)
                {
                    relation_types.push(RelationTypeDef {
                        aliases: Vec::new(),
                        roles: Default::default(),
                        name,
                        description: l.description,
                        source: l.source,
                        target: l.target,
                        properties: BTreeMap::new(),
                        cardinality: None,
                        iri: None,
                        iri_source: None,
                        same_as: Vec::new(),
                        subclass_of: None,
                        disjoint_with: Vec::new(),
                        key_columns: Vec::new(),
                        key_name: None,
                        label: None,
                        separator: None,
                    });
                }
            }
            _ => unread.add("term_relations to a concept", text),
        }
    }
}

/// Converts an auto-ontology-mcp export (any shape [`looks_like_aom_schema`] accepts).
/// SQL text as written, `None` when missing or blank.
fn raw_sql(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// `source` of a saved query read from the export's `example_queries`.
pub const SAVED_FROM_EXAMPLE: &str = "example_query";
/// `source` of a saved query read from a Term's `kind: "query"` SQL attribute.
pub const SAVED_FROM_SQL_ATTRIBUTE: &str = "sql_attribute";

/// The saved SQL queries auto-ontology-mcp grounds `validate_sql` / `run_sql` on (AOM-299):
/// each Term's `kind: "query"` SQL attributes that are not deprecated, then every example
/// query with `sql`, in the export's order.
fn saved_queries_of(terms: &[Value], examples: Option<&Value>) -> Vec<SavedQuery> {
    let mut out = Vec::new();
    for t in terms {
        let Some(term) = opt_str(t.get("name")) else {
            continue;
        };
        for a in t
            .get("sql_attributes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if opt_str(a.get("kind")).as_deref() != Some("query")
                || opt_str(a.get("status")).as_deref() == Some("deprecated")
            {
                continue;
            }
            let (Some(name), Some(sql)) = (opt_str(a.get("name")), raw_sql(a.get("expression")))
            else {
                continue;
            };
            out.push(SavedQuery {
                fingerprint: sql_fingerprint(&sql),
                name,
                sql,
                source: SAVED_FROM_SQL_ATTRIBUTE.into(),
                term: Some(term.clone()),
            });
        }
    }
    for e in examples.and_then(Value::as_array).into_iter().flatten() {
        let Some(sql) = raw_sql(e.get("sql")) else {
            continue;
        };
        let name = opt_str(e.get("question"))
            .or_else(|| opt_str(e.get("name")))
            .unwrap_or_default();
        out.push(SavedQuery {
            fingerprint: sql_fingerprint(&sql),
            name,
            sql,
            source: SAVED_FROM_EXAMPLE.into(),
            term: None,
        });
    }
    out
}

pub fn schema_from_aom(v: &Value) -> Result<OntologySchema, String> {
    schema_from_aom_with_warnings(v).map(|(s, _)| s)
}

/// [`schema_from_aom`] plus one warning per kind of export content it did not read.
pub fn schema_from_aom_with_warnings(v: &Value) -> Result<(OntologySchema, Vec<String>), String> {
    if let Some(inner) = unwrap_reply(v) {
        return schema_from_aom_with_warnings(&inner);
    }
    let problems = export_problems(v);
    if problems.is_empty() {
        debug!("auto-ontology-mcp export matches export_ontology.v1 (or is no v1 document)");
    } else {
        for p in &problems {
            warn!(problem = %p, "auto-ontology-mcp export does not match export_ontology.v1");
        }
        if !v.get("terms").is_some_and(Value::is_array) {
            warn!("auto-ontology-mcp export rejected: no `terms` array");
            return Err(format!(
                "does not match export_ontology.v1: {}",
                problems.join("; ")
            ));
        }
    }
    let mut entity_types: Vec<EntityTypeDef> = Vec::new();
    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let mut links: Vec<Link> = Vec::new();
    let mut bodies: HashMap<String, String> = HashMap::new();
    let mut unread = Unread::default();
    // (owner type, raw constraint); the export may also list them at its root.
    let mut constraints: Vec<(String, Value)> = v
        .get("constraints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| (String::new(), c.clone()))
        .collect();
    // Table -> entity type, to match a join with the ref column it comes from.
    let mut entity_of_table: HashMap<String, String> = HashMap::new();
    let (mut skipped_builtin, mut skipped_concepts) = (0usize, 0usize);
    let mut saved_queries: Vec<SavedQuery> = Vec::new();
    let keys_of = |o: &Value| {
        let mut k = str_or_list(o.get("keys"));
        for x in str_or_list(o.get("key")) {
            if !k.contains(&x) {
                k.push(x);
            }
        }
        if let Some(ont) = o.get("ontology").filter(|v| v.is_object()) {
            for x in str_or_list(ont.get("key"))
                .into_iter()
                .chain(str_or_list(ont.get("keys")))
            {
                if !k.contains(&x) {
                    k.push(x);
                }
            }
        }
        k
    };
    if let Some(list) = define_entity_list(v) {
        for d in list {
            let name = opt_str(d.get("name")).ok_or("define_entity item without a name")?;
            let mut et = entity_from_columns(
                &name,
                opt_str(d.get("description")),
                str_list(d.get("synonyms")),
                keys_of(d),
                d["columns"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                &mut relation_types,
                &mut constraints,
                &mut unread,
            );
            term_rules(
                &mut et,
                d,
                &mut relation_types,
                &mut links,
                &mut constraints,
                &mut unread,
            );
            entity_types.push(et);
        }
        // Our own output: the `save_concept` calls named after an entity type.
        for c in v
            .get("concepts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = opt_str(c.get("name")) else {
                continue;
            };
            if !entity_types.iter().any(|e| e.name == name) {
                continue;
            }
            links_of(&name, c.get("relations"), &mut links);
            if let Some(b) = opt_str(c.get("body")) {
                bodies.insert(name, b);
            }
        }
    } else {
        let terms = v
            .get("terms")
            .and_then(Value::as_array)
            .ok_or("auto-ontology-mcp export without `terms`")?;
        let mut builtin_tables: HashSet<String> = HashSet::new();
        for t in terms {
            let Some(name) = opt_str(t.get("name")) else {
                continue;
            };
            let description = opt_str(t.get("description"));
            let synonyms = str_list(t.get("synonyms"));
            if let Some(spec) = t.get("spec").filter(|s| s.is_object()) {
                if spec.get("builtin").and_then(Value::as_bool) == Some(true) {
                    skipped_builtin += 1;
                    if let Some(tb) = opt_str(spec.get("table")).or_else(|| opt_str(t.get("table")))
                    {
                        builtin_tables.insert(tb);
                    }
                    continue;
                }
                let mut keys = keys_of(spec);
                for k in keys_of(t) {
                    if !keys.contains(&k) {
                        keys.push(k);
                    }
                }
                let mut et = entity_from_columns(
                    &name,
                    description,
                    synonyms,
                    keys,
                    spec["columns"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                    &mut relation_types,
                    &mut constraints,
                    &mut unread,
                );
                term_rules(
                    &mut et,
                    t,
                    &mut relation_types,
                    &mut links,
                    &mut constraints,
                    &mut unread,
                );
                term_rules(
                    &mut et,
                    spec,
                    &mut relation_types,
                    &mut links,
                    &mut constraints,
                    &mut unread,
                );
                if let Some(tb) = opt_str(spec.get("table")).or_else(|| opt_str(t.get("table"))) {
                    entity_of_table.insert(tb, name.clone());
                }
                if let Some(b) = opt_str(t.get("body")) {
                    bodies.insert(name, b);
                }
                entity_types.push(et);
            } else if t.get("kind").and_then(Value::as_str) == Some("concept")
                || t.get("table").is_none_or(Value::is_null)
            {
                skipped_concepts += 1;
            } else {
                // A database Term: its mapped columns, untyped in the export.
                let mut et = entity_from_columns(
                    &name,
                    description,
                    synonyms,
                    keys_of(t),
                    t["columns"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                    &mut relation_types,
                    &mut constraints,
                    &mut unread,
                );
                term_rules(
                    &mut et,
                    t,
                    &mut relation_types,
                    &mut links,
                    &mut constraints,
                    &mut unread,
                );
                if let Some(tb) = opt_str(t.get("table")) {
                    entity_of_table.insert(tb, name.clone());
                }
                if let Some(b) = opt_str(t.get("body")) {
                    bodies.insert(name, b);
                }
                entity_types.push(et);
            }
        }
        links_of("", v.get("term_relations"), &mut links);
        // Joins between the user's own tables (a `set_relationship`), not the store's
        // bookkeeping columns (`_source_id`) or its built-in tables.
        let table_of = |side: &str| side.split('.').next().unwrap_or_default().to_string();
        let mut keys: Vec<DeclaredKey> = Vec::new();
        let mut dropped: HashSet<String> = HashSet::new();
        for r in v
            .get("relationships")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(src), Some(dst)) = (opt_str(r.get("source")), opt_str(r.get("target")))
            else {
                continue;
            };
            let internal = src.split('.').nth(1).is_some_and(|c| c.starts_with('_'))
                || builtin_tables.contains(&table_of(&src))
                || builtin_tables.contains(&table_of(&dst));
            if internal {
                continue;
            }
            // The join a ref column makes: its cardinality is that relation type's.
            let ref_rel = src.split_once('.').and_then(|(tb, col)| {
                let source = entity_of_table.get(tb)?;
                let target = entity_of_table.get(&table_of(&dst))?;
                let name = relation_name(col);
                relation_types
                    .iter_mut()
                    .find(|r| r.source == *source && r.target == *target && r.name == name)
            });
            match ref_rel {
                Some(rel) => {
                    if let Some(c) = opt_str(r.get("cardinality"))
                        .filter(|c| super::Cardinality::parse(c).is_some())
                    {
                        rel.cardinality = Some(c);
                    }
                }
                None => {
                    let names = str_or_list(r.get("constraints"));
                    // A pair a person rejected is no join, and drops every key it is in
                    // (as auto-ontology-mcp drops the key from its join paths).
                    if opt_str(r.get("status")).as_deref() == Some("rejected") {
                        unread.add("table relationships", format!("{src} = {dst}"));
                        dropped.extend(names);
                        continue;
                    }
                    if names.is_empty() {
                        unread.add("table relationships", format!("{src} = {dst}"));
                    }
                    let cardinality = opt_str(r.get("cardinality"));
                    for name in names {
                        let pair = (src.clone(), dst.clone(), cardinality.clone());
                        match keys.iter_mut().find(|k| k.name == name) {
                            Some(k) => k.pairs.push(pair),
                            None => keys.push(DeclaredKey {
                                name,
                                pairs: vec![pair],
                            }),
                        }
                    }
                }
            }
        }
        keys.retain(|k| {
            let keep = !dropped.contains(&k.name);
            if !keep {
                unread.add("keys with a rejected pair", k.name.clone());
            }
            keep
        });
        let key_count = keys.len();
        relations_from_keys(keys, &entity_of_table, &mut relation_types, &mut unread);
        if key_count > 0 {
            info!(
                keys = key_count,
                "auto-ontology-mcp declared keys read as relation types"
            );
        }
        saved_queries = saved_queries_of(terms, v.get("example_queries"));
        // Before saved SQL was read (AOM-299) every example was "not read"; an export with
        // no example SQL keeps that wording so its `meta.warnings` bytes stay the same.
        let any_example_sql = v
            .get("example_queries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|g| opt_str(g.get("sql")).is_some());
        let example_kind = if any_example_sql {
            "example queries without sql"
        } else {
            "example queries"
        };
        for (key, kind) in [
            ("glossary", "glossary entries"),
            ("example_queries", example_kind),
        ] {
            for g in v.get(key).and_then(Value::as_array).into_iter().flatten() {
                if key == "example_queries" && opt_str(g.get("sql")).is_some() {
                    continue;
                }
                let label = opt_str(g.get("name"))
                    .or_else(|| opt_str(g.get("term")))
                    .or_else(|| opt_str(g.get("question")))
                    .unwrap_or_else(|| "?".to_string());
                unread.add(kind, label);
            }
        }
    }
    apply_links(
        &mut entity_types,
        &mut relation_types,
        links,
        &bodies,
        &mut unread,
    );
    // A ref to an entity the export does not define has no end to land on (except `*`).
    let before = relation_types.len();
    relation_types.retain(|r| r.target == "*" || entity_types.iter().any(|e| e.name == r.target));
    let dangling_refs = before - relation_types.len();
    // Two entities may share an English relation name: when a preceding relation with the
    // same base name points to the same target, or `base` already equals or ends with the
    // target's relation name (`COPY` -> `Copy`, `HAS_CUSTOMER` -> `Customer`), disambiguate
    // with the source type first (`COPY_LOAN`, `MEMBER_LOAN`, `HAS_CUSTOMER_SESSION`),
    // otherwise with the target first, then the other end, then a number.
    let mut seen: Vec<String> = Vec::new();
    let mut prior_bases: Vec<(String, String)> = Vec::new();
    for r in &mut relation_types {
        let base = r.name.clone();
        if seen.contains(&base) {
            let target_suf = relation_name(&r.target);
            let source_suf = relation_name(&r.source);
            let same_target = prior_bases
                .iter()
                .any(|(b, t)| *b == base && *t == r.target);
            let redundant_target = base == target_suf || base.ends_with(&format!("_{target_suf}"));
            let (first, second) = if same_target || redundant_target {
                (
                    format!("{base}_{source_suf}"),
                    (!redundant_target).then(|| format!("{base}_{target_suf}")),
                )
            } else {
                (
                    format!("{base}_{target_suf}"),
                    Some(format!("{base}_{source_suf}")),
                )
            };
            let mut name = first;
            if seen.contains(&name) {
                if let Some(alt) = second {
                    if !seen.contains(&alt) {
                        name = alt;
                    }
                }
            }
            let mut n = 2usize;
            while seen.contains(&name) {
                name = format!("{base}_{n}");
                n += 1;
            }
            r.name = name;
        }
        prior_bases.push((base, r.target.clone()));
        seen.push(r.name.clone());
    }
    // A `ref:` column may declare `subclass_of` naming a super-relation that has no
    // column of its own in the export; declare it as an open `* -> *` relation type
    // so `OntologySchema::validate()` accepts the inheritance chain.
    let parents: Vec<String> = relation_types
        .iter()
        .filter_map(|r| r.subclass_of.clone())
        .filter(|p| !p.trim().is_empty() && !seen.contains(p))
        .collect();
    for parent in parents {
        if !seen.contains(&parent) {
            seen.push(parent.clone());
            relation_types.push(RelationTypeDef {
                aliases: Vec::new(),
                roles: Default::default(),
                name: parent,
                description: None,
                source: "*".into(),
                target: "*".into(),
                properties: BTreeMap::new(),
                cardinality: None,
                iri: None,
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: None,
                disjoint_with: Vec::new(),
                key_columns: Vec::new(),
                key_name: None,
                label: None,
                separator: None,
            });
        }
    }
    if entity_types.is_empty() {
        return Err("auto-ontology-mcp export has no entity with columns".to_string());
    }
    let mut schema = OntologySchema {
        entity_types,
        relation_types,
        constraints: Vec::new(),
        saved_queries: Vec::new(),
    };
    read_constraints(&mut schema, constraints, &mut unread);
    let OntologySchema {
        entity_types,
        relation_types,
        constraints,
        saved_queries: _,
    } = schema;
    if !saved_queries.is_empty() {
        info!(
            saved_queries = saved_queries.len(),
            example_queries = saved_queries
                .iter()
                .filter(|q| q.source == SAVED_FROM_EXAMPLE)
                .count(),
            "auto-ontology-mcp saved queries read"
        );
    }
    let mut warnings = problem_warnings(&problems);
    warnings.extend(unread.warnings());
    info!(
        entity_types = entity_types.len(),
        relation_types = relation_types.len(),
        subclass_of = entity_types
            .iter()
            .filter(|e| e.subclass_of.is_some())
            .count(),
        same_as = entity_types.iter().map(|e| e.same_as.len()).sum::<usize>(),
        disjoint_with = entity_types
            .iter()
            .map(|e| e.disjoint_with.len())
            .sum::<usize>(),
        constraints = constraints.len(),
        dangling_refs,
        skipped_builtin,
        skipped_concepts,
        unread_kinds = warnings.len(),
        "auto-ontology-mcp schema converted"
    );
    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints,
            saved_queries,
        },
        warnings,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn malformed_v1_export_names_each_problem_by_json_path() {
        let v = json!({
            "format": "auto-ontology-mcp/v1",
            "tables": {},
            "terms": [
                {"name": "Company", "spec": {"table": "company", "columns": [
                    {"name": "name", "type": "text"}]}},
                {"name": "Person", "synonyms": "people", "spec": {"columns": [
                    {"name": "name", "type": "text"},
                    {"name": "employer_id", "type": "ref", "ref": "Employer"},
                    {"name": "team_id", "type": "ref:Team"},
                    {"type": "text"}]}},
                {"table": "orphans"}
            ]
        });
        let problems = export_problems(&v);
        assert_eq!(
            problems,
            [
                "tables: expected an array, got an object",
                "terms[1].synonyms: expected an array, got a string",
                "terms[1].spec.table: Field required",
                "terms[1].spec.columns[1].ref: no Term named `Employer` to refer to",
                "terms[1].spec.columns[2].type: no Term named `Team` to refer to",
                "terms[1].spec.columns[3].name: Field required",
                "terms[2].name: Field required",
            ]
        );
        let (s, w) = schema_from_aom_with_warnings(&v).unwrap();
        assert!(s.entity_types.iter().any(|e| e.name == "Company"));
        assert!(w.contains(
            &"auto-ontology-mcp export: does not match export_ontology.v1: terms[1].spec.table: Field required"
                .to_string()
        ));
    }

    #[test]
    fn v1_export_without_terms_array_is_an_error_with_its_path() {
        let err = schema_from_aom_with_warnings(&json!({
            "format": "auto-ontology-mcp/v1", "terms": {"Company": {}}
        }))
        .unwrap_err();
        assert_eq!(
            err,
            "does not match export_ontology.v1: terms: expected an array, got an object"
        );
    }

    #[test]
    fn legacy_v1_export_with_format_and_terms_only_reads_without_problems() {
        let v = json!({"format": "auto-ontology-mcp/v1", "terms": [
            {"name": "Company", "spec": {"table": "company", "columns": [
                {"name": "name", "type": "text"}]}},
            {"name": "Person", "spec": {"table": "person", "columns": [
                {"name": "name", "type": "text"},
                {"name": "employer_id", "type": "ref:Company"}]}}
        ]});
        assert!(export_problems(&v).is_empty());
        let (s, w) = schema_from_aom_with_warnings(&v).unwrap();
        assert_eq!(s.relation_types[0].target, "Company");
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn many_problems_are_capped_with_a_count() {
        let terms: Vec<Value> = (0..12).map(|i| json!({"table": format!("t{i}")})).collect();
        let w = problem_warnings(&export_problems(&json!({
            "format": "auto-ontology-mcp/v1", "terms": terms
        })));
        assert_eq!(w.len(), 11);
        assert_eq!(
            w[10],
            "auto-ontology-mcp export: 2 more export_ontology.v1 problem(s) not listed"
        );
    }

    #[test]
    fn known_entities_v1_item_problem_is_an_error_with_its_path() {
        let err = crate::schema::known_entities_from_value(json!({
            "format": "auto-ontology-mcp/v1", "terms": [],
            "known_entities": [{"type": "Company", "name": "Acme"}, {"type": 3, "name": "Beta"}]
        }))
        .unwrap_err();
        assert_eq!(
            err,
            "known entities: does not match export_ontology.v1: known_entities[1].type: expected a string, got a number"
        );
    }

    #[test]
    fn example_queries_without_any_sql_keep_the_legacy_warning() {
        let base = json!({"format": "auto-ontology-mcp/v1", "terms": [
            {"name": "Order", "spec": {"table": "orders", "columns": [
                {"name": "order_id", "type": "text"}]}}]});
        let mut only_text = base.clone();
        only_text["example_queries"] = json!([{"question": "Which orders?"}]);
        let (_, w) = schema_from_aom_with_warnings(&only_text).unwrap();
        assert_eq!(
            w,
            ["auto-ontology-mcp export: example queries not read (1): Which orders?"]
        );
        let mut mixed = base;
        mixed["example_queries"] = json!([
            {"question": "Which orders?"},
            {"question": "How many?", "sql": "SELECT count(*) FROM orders"}
        ]);
        let (_, w) = schema_from_aom_with_warnings(&mixed).unwrap();
        assert_eq!(
            w,
            ["auto-ontology-mcp export: example queries without sql not read (1): Which orders?"]
        );
    }

    #[test]
    fn define_entity_list_converts_refs_to_relations() {
        let v = json!([
            {"name": "Organization", "table": "organizations", "keys": ["name"],
             "columns": [{"name": "name", "type": "text", "required": true}]},
            {"name": "Person", "keys": ["name"], "columns": [
                {"name": "name", "type": "text"},
                {"name": "age", "type": "integer"},
                {"name": "employer_id", "type": "ref:Organization"}]}
        ]);
        assert!(looks_like_aom_schema(&v));
        let s = schema_from_aom(&v).unwrap();
        assert_eq!(s.entity_types.len(), 2);
        assert_eq!(s.entity_types[1].properties["age"].prop_type, "integer");
        assert_eq!(s.relation_types[0].name, "EMPLOYER");
        assert_eq!(s.relation_types[0].target, "Organization");
        s.validate().unwrap();
    }

    #[test]
    fn entity_terms_give_back_links_iris_and_enums() {
        let v = json!({
            "format": "auto-ontology-mcp/v1",
            "terms": [
                {"name": "Staff", "spec": {"table": "staffs", "keys": ["name"],
                 "columns": [{"name": "name", "type": "text"}]}},
                {"name": "Employee", "body": "## Ontology\n- IRI: https://schema.org/Person\n- Same as: http://xmlns.com/foaf/0.1/Person",
                 "spec": {"table": "employees", "keys": ["name"], "columns": [
                    {"name": "name", "type": "text"},
                    {"name": "level", "type": "text", "enum_values": ["junior", "senior"]}]}},
                {"name": "Team", "spec": {"table": "teams", "keys": ["name"],
                 "columns": [{"name": "name", "type": "text"}]}},
                {"name": "Person", "spec": {"table": "persons", "keys": ["name"],
                 "columns": [{"name": "name", "type": "text"}]}},
                {"name": "Alex Chen", "kind": "concept", "table": null}
            ],
            "term_relations": [
                {"source": "Employee", "relation": "is_a", "target": "Staff"},
                {"source": "Employee", "relation": "member_of", "target": "Team",
                 "description": "Relation type MEMBER_OF from Employee to Team"},
                {"source": "Employee", "relation": "works_in", "target": "Team"},
                {"source": "Person", "relation": "same_as", "target": "Employee"},
                {"source": "Person", "relation": "is_a", "target": "Staff"},
                {"source": "Alex Chen", "relation": "member_of", "target": "Core"},
                {"source": "Team", "relation": "related_to", "target": "Alex Chen"}
            ]
        });
        let (s, w) = schema_from_aom_with_warnings(&v).unwrap();
        let et = |n: &str| s.entity_types.iter().find(|e| e.name == n).unwrap();
        assert_eq!(et("Employee").subclass_of.as_deref(), Some("Staff"));
        assert_eq!(
            et("Employee").iri.as_deref(),
            Some("https://schema.org/Person")
        );
        assert_eq!(et("Employee").iri_source, Some(IriSource::User));
        assert_eq!(et("Employee").same_as, ["http://xmlns.com/foaf/0.1/Person"]);
        assert_eq!(
            et("Employee").properties["level"].enum_values,
            Some(vec!["junior".to_string(), "senior".to_string()])
        );
        assert_eq!(et("Person").same_as, ["Employee"]);
        assert_eq!(et("Person").subclass_of.as_deref(), Some("Staff"));
        let rels: Vec<(&str, &str, &str)> = s
            .relation_types
            .iter()
            .map(|r| (r.name.as_str(), r.source.as_str(), r.target.as_str()))
            .collect();
        assert_eq!(
            rels,
            [
                ("MEMBER_OF", "Employee", "Team"),
                ("WORKS_IN", "Employee", "Team")
            ]
        );
        assert_eq!(w.len(), 2, "{w:#?}");
        assert!(
            w[0].contains("term_relations from a concept not read (1)"),
            "{w:#?}"
        );
        assert!(
            w[1].contains("term_relations to a concept not read (1)"),
            "{w:#?}"
        );
        s.validate().unwrap();
    }

    #[test]
    fn plain_schema_is_not_aom() {
        let v = json!({"entity_types": [{"name": "A", "properties": {}}]});
        assert!(!looks_like_aom_schema(&v));
    }

    #[test]
    fn overlaps_term_relation_warns_instead_of_creating_relation_type() {
        let v = json!({
            "format": "auto-ontology-mcp/v1",
            "terms": [
                {"name": "Employee", "spec": {"table": "employees", "keys": ["name"],
                 "columns": [{"name": "name", "type": "text"}]}},
                {"name": "Contractor", "spec": {"table": "contractors", "keys": ["name"],
                 "columns": [{"name": "name", "type": "text"}]}}
            ],
            "term_relations": [
                {
                    "source": "Employee",
                    "relation": "overlaps",
                    "target": "Contractor",
                    "proof_id": "lean-proof-overlaps-1"
                }
            ]
        });
        let (s, w) = schema_from_aom_with_warnings(&v).unwrap();
        s.validate().unwrap();
        assert!(
            !s.relation_types.iter().any(|r| r.name == "OVERLAPS"),
            "overlaps must not become a domain relation type: {:?}",
            s.relation_types
        );
        assert!(
            w.iter()
                .any(|msg| msg.contains("overlaps class mappings not read (1)")
                    && msg.contains("Employee overlaps Contractor")),
            "expected overlaps class mapping warning, got: {w:#?}"
        );
    }

    #[test]
    fn duplicate_ref_columns_disambiguate_by_source_instead_of_repeating_target() {
        let define_entities = json!({
            "entities": [
                {
                    "name": "Branch",
                    "table": "branches",
                    "keys": ["name"],
                    "columns": [
                        {"name": "name", "type": "text", "required": true},
                        {"name": "city", "type": "text"}
                    ]
                },
                {
                    "name": "Member",
                    "table": "members",
                    "keys": ["name"],
                    "columns": [
                        {"name": "name", "type": "text", "required": true},
                        {"name": "home_branch", "type": "ref:Branch"}
                    ]
                },
                {
                    "name": "Copy",
                    "table": "copies",
                    "keys": ["copy_code"],
                    "columns": [
                        {"name": "copy_code", "type": "text", "required": true},
                        {"name": "branch", "type": "ref:Branch"}
                    ]
                },
                {
                    "name": "Hold",
                    "table": "holds",
                    "keys": ["hold_code"],
                    "columns": [
                        {"name": "hold_code", "type": "text", "required": true},
                        {"name": "member", "type": "ref:Member"},
                        {"name": "copy", "type": "ref:Copy"},
                        {"name": "requested_by", "type": "ref:Member"}
                    ]
                },
                {
                    "name": "Loan",
                    "table": "loans",
                    "keys": ["loan_code"],
                    "columns": [
                        {"name": "loan_code", "type": "text", "required": true},
                        {"name": "member", "type": "ref:Member"},
                        {"name": "copy", "type": "ref:Copy"},
                        {"name": "requested_by", "type": "ref:Member"}
                    ]
                }
            ]
        });
        let export_doc = json!({
            "format": "auto-ontology-mcp/v1",
            "terms": define_entities["entities"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| json!({
                    "name": e["name"],
                    "table": e["table"],
                    "spec": {
                        "table": e["table"],
                        "keys": e["keys"],
                        "columns": e["columns"]
                    }
                }))
                .collect::<Vec<_>>(),
            "relationships": [
                {"source": "members.home_branch_id", "target": "branches.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "copies.branch_id", "target": "branches.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "holds.member_id", "target": "members.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "holds.copy_id", "target": "copies.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "holds.requested_by_id", "target": "members.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "loans.member_id", "target": "members.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "loans.copy_id", "target": "copies.id", "status": "accepted", "cardinality": "many_to_one"},
                {"source": "loans.requested_by_id", "target": "members.id", "status": "accepted", "cardinality": "many_to_one"}
            ]
        });

        for (label, doc) in [
            ("auto_ontology_mcp", &define_entities),
            ("export_ontology", &export_doc),
        ] {
            let (s, ws) = schema_from_aom_with_warnings(doc).unwrap();
            s.validate().unwrap();
            assert!(ws.is_empty(), "{label}: unexpected warnings {ws:#?}");
            let rels: Vec<(&str, &str, &str)> = s
                .relation_types
                .iter()
                .map(|r| (r.name.as_str(), r.source.as_str(), r.target.as_str()))
                .collect();
            assert_eq!(
                rels,
                [
                    ("HOME_BRANCH", "Member", "Branch"),
                    ("BRANCH", "Copy", "Branch"),
                    ("MEMBER", "Hold", "Member"),
                    ("COPY", "Hold", "Copy"),
                    ("REQUESTED_BY", "Hold", "Member"),
                    ("MEMBER_LOAN", "Loan", "Member"),
                    ("COPY_LOAN", "Loan", "Copy"),
                    ("REQUESTED_BY_LOAN", "Loan", "Member"),
                ],
                "{label}"
            );
            assert!(
                !s.relation_types
                    .iter()
                    .any(|r| r.name == "COPY_COPY" || r.name == "MEMBER_MEMBER"),
                "{label}: {rels:?}"
            );
        }

        // Different targets whose base name does not end with the target still disambiguate by target first.
        let diff_targets = json!([
            {"name": "Project", "keys": ["name"], "columns": [{"name": "name", "type": "text"}]},
            {"name": "Account", "keys": ["name"], "columns": [{"name": "name", "type": "text"}]},
            {"name": "Person", "keys": ["name"], "columns": [
                {"name": "name", "type": "text"},
                {"name": "lead", "type": "ref:Project"}
            ]},
            {"name": "Deal", "keys": ["name"], "columns": [
                {"name": "name", "type": "text"},
                {"name": "lead", "type": "ref:Account"}
            ]}
        ]);
        let s = schema_from_aom(&diff_targets).unwrap();
        let rels: Vec<(&str, &str, &str)> = s
            .relation_types
            .iter()
            .map(|r| (r.name.as_str(), r.source.as_str(), r.target.as_str()))
            .collect();
        assert_eq!(
            rels,
            [
                ("LEAD", "Person", "Project"),
                ("LEAD_ACCOUNT", "Deal", "Account")
            ]
        );
    }
}
